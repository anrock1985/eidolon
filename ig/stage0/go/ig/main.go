package main

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"strconv"
	"syscall"
	"time"
	"unsafe"
)

const (
	version     = 1
	hello       = 1
	setMarker   = 2
	snapshot    = 3
	windowState = 4
	response    = 100
	windowEvent = 101
	errorReply  = 102
)

var pipeServerPID = syscall.NewLazyDLL("kernel32.dll").NewProc("GetNamedPipeServerProcessId")

func connect(pid uint32) (*os.File, error) {
	name := fmt.Sprintf(`\\.\pipe\lineage2-stage0-%d`, pid)
	deadline := time.Now().Add(6 * time.Second)
	for {
		file, err := os.OpenFile(name, os.O_RDWR, 0)
		if err == nil {
			var server uint32
			ok, _, queryErr := pipeServerPID.Call(file.Fd(), uintptr(unsafe.Pointer(&server)))
			if ok == 0 || server != pid {
				file.Close()
				return nil, fmt.Errorf("pipe server PID mismatch expected=%d actual=%d status=%v", pid, server, queryErr)
			}
			return file, nil
		}
		if time.Now().After(deadline) {
			return file, err
		}
		time.Sleep(25 * time.Millisecond)
	}
}

type session struct {
	pipe     *os.File
	sequence uint32
}

func (s *session) read() (kind, id, value uint32, err error) {
	var data [16]byte
	if _, err = io.ReadFull(s.pipe, data[:]); err != nil {
		return
	}
	if binary.LittleEndian.Uint32(data[:4]) != version {
		err = errors.New("unexpected protocol version")
		return
	}
	kind = binary.LittleEndian.Uint32(data[4:8])
	id = binary.LittleEndian.Uint32(data[8:12])
	value = binary.LittleEndian.Uint32(data[12:])
	if kind == windowEvent {
		if id != s.sequence+1 || value > 1 {
			err = errors.New("invalid event sequence or value")
			return
		}
		s.sequence = id
		fmt.Printf("ig event=window_state sequence=%d minimized=%d\n", id, value)
	}
	return
}

func (s *session) request(kind, id, value uint32) (uint32, error) {
	return s.exchange(version, kind, id, value, response)
}

func (s *session) exchange(wireVersion, kind, id, value, expectedReply uint32) (uint32, error) {
	var data [16]byte
	for index, field := range [...]uint32{wireVersion, kind, id, value} {
		binary.LittleEndian.PutUint32(data[4*index:], field)
	}
	start := time.Now()
	if written, err := s.pipe.Write(data[:]); err != nil {
		return 0, err
	} else if written != len(data) {
		return 0, io.ErrShortWrite
	}
	for {
		reply, requestID, result, err := s.read()
		if err != nil {
			return 0, err
		}
		if reply == windowEvent {
			continue
		}
		if reply != expectedReply || requestID != id {
			return 0, fmt.Errorf("unexpected reply kind=%d id=%d result=%d", reply, requestID, result)
		}
		fmt.Printf("ig phase=response operation=%d id=%d value=%d rtt_us=%d\n",
			kind, id, result, time.Since(start).Microseconds())
		return result, nil
	}
}

func verify(s *session, kind, id, input, expected uint32) error {
	actual, err := s.request(kind, id, input)
	if err != nil {
		return err
	}
	if actual != expected {
		return fmt.Errorf("operation %d returned %d, expected %d", kind, actual, expected)
	}
	return nil
}

func run(pid, samples uint32, watch bool) error {
	for generation := 1; generation <= 2; generation++ {
		pipe, err := connect(pid)
		if err != nil {
			return err
		}
		fmt.Printf("ig phase=connected generation=%d host_pid=%d\n", generation, pid)
		s := &session{pipe: pipe}
		err = exercise(s, pid, samples, generation, watch)
		closeErr := pipe.Close()
		if err != nil || closeErr != nil {
			return errors.Join(err, closeErr)
		}
	}
	return nil
}

func exercise(s *session, pid, samples uint32, generation int, watch bool) error {
	if err := verify(s, hello, 1, 0, pid); err != nil {
		return err
	}
	if generation == 1 {
		for _, test := range [...]struct{ revision, operation, expected uint32 }{
			{version + 1, hello, 12},
			{version, 99, 13},
		} {
			result, err := s.exchange(test.revision, test.operation, 20000+test.expected, 0, errorReply)
			if err != nil {
				return err
			}
			if result != test.expected {
				return fmt.Errorf("wrong diagnostic code: got %d expected %d", result, test.expected)
			}
		}
		if err := verify(s, setMarker, 2, 731, 731); err != nil {
			return err
		}
		for index := uint32(0); index < samples; index++ {
			if err := verify(s, snapshot, index+3, 0, 731); err != nil {
				return err
			}
		}
		return nil
	}
	if err := verify(s, snapshot, 2, 0, 731); err != nil {
		return err
	}
	if _, err := s.request(windowState, 3, 0); err != nil {
		return err
	}
	if watch {
		fmt.Println("ig phase=watch_ready action=minimize_then_restore_host")
		minimized := false
		for {
			kind, _, value, err := s.read()
			if err != nil {
				return err
			}
			if kind == windowEvent {
				if minimized && value == 0 {
					break
				}
				minimized = minimized || value == 1
			}
		}
	}
	return verify(s, setMarker, 4, 0, 0)
}

func main() {
	if len(os.Args) != 4 || (os.Args[3] != "auto" && os.Args[3] != "watch") {
		fmt.Fprintln(os.Stderr, "Usage: stage0-ig.exe HOST_PID SAMPLES auto|watch")
		os.Exit(2)
	}
	pid, pidErr := strconv.ParseUint(os.Args[1], 10, 32)
	samples, samplesErr := strconv.ParseUint(os.Args[2], 10, 32)
	if pidErr != nil || samplesErr != nil || pid == 0 || samples > 10000 {
		fmt.Fprintln(os.Stderr, "ERR-STAGE0-020 invalid PID or sample count")
		os.Exit(2)
	}
	fmt.Printf("ig phase=start language=go pid=%d samples=%d\n", os.Getpid(), samples)
	if err := run(uint32(pid), uint32(samples), os.Args[3] == "watch"); err != nil {
		fmt.Fprintf(os.Stderr, "ERR-STAGE0-021 %v\n", err)
		os.Exit(21)
	}
	fmt.Println("ig phase=passed")
}
