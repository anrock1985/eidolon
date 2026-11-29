package main

/*
#include <windows.h>
#include <stdint.h>
*/
import "C"

import (
	"encoding/binary"
	"fmt"
	"os"
	"sync/atomic"
	"syscall"
	"time"
	"unsafe"
)

var (
	minimized     atomic.Uint32
	currentMarker atomic.Uint32
	activePipe    syscall.Handle
	pipeConnected atomic.Bool
	eventSeq      atomic.Uint32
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

	// Недостающие в syscall константы Windows
	ERROR_PIPE_CONNECTED = syscall.Errno(535)
	ERROR_NO_DATA        = syscall.Errno(232)
)

var (
	kernel32 = syscall.NewLazyDLL("kernel32.dll")
	user32   = syscall.NewLazyDLL("user32.dll")
	advapi32 = syscall.NewLazyDLL("advapi32.dll")

	createPipe     = kernel32.NewProc("CreateNamedPipeW")
	connectPipe    = kernel32.NewProc("ConnectNamedPipe")
	disconnectPipe = kernel32.NewProc("DisconnectNamedPipe")
	setWindowText  = user32.NewProc("SetWindowTextW")
	isIconic       = user32.NewProc("IsIconic")
	convertSd      = advapi32.NewProc("ConvertStringSecurityDescriptorToSecurityDescriptorW")
)

//export Stage0Version
func Stage0Version() C.uint { return 1 }

//export Stage0SetMarker
func Stage0SetMarker(marker C.uint) C.uint {
	return C.uint(currentMarker.Swap(uint32(marker)))
}

//export Stage0Marker
func Stage0Marker() C.uint {
	return C.uint(currentMarker.Load())
}

//export Stage0ObserveWindow
func Stage0ObserveWindow(state C.uint) C.uint {
	minimized.Store(uint32(state))
	return state
}

//export Stage0Snapshot
func Stage0Snapshot() C.uint {
	return C.uint(minimized.Load())
}

//export Stage0Init
func Stage0Init(hwnd C.uintptr_t) C.int {
	go runPipeServer(uintptr(hwnd))
	go pollWindowState(uintptr(hwnd))
	return 0
}

func runPipeServer(hwnd uintptr) {
	pid := os.Getpid()
	name := fmt.Sprintf(`\\.\pipe\lineage2-stage0-%d`, pid)

	sd, _ := syscall.UTF16PtrFromString("D:P(A;;GA;;;OW)(A;;GA;;;SY)")
	var secAttr syscall.SecurityAttributes
	var descriptor uintptr
	r1, _, _ := convertSd.Call(uintptr(unsafe.Pointer(sd)), uintptr(1), uintptr(unsafe.Pointer(&descriptor)), 0)
	if r1 == 0 {
		return
	}
	secAttr.Length = uint32(unsafe.Sizeof(secAttr))
	secAttr.SecurityDescriptor = descriptor

	pipeName, _ := syscall.UTF16PtrFromString(name)

	for {
		h, _, err := createPipe.Call(
			uintptr(unsafe.Pointer(pipeName)),
			uintptr(3|0x00080000), // PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
			uintptr(4|2|1|8),      // PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS
			1, 4096, 4096, 0, uintptr(unsafe.Pointer(&secAttr)),
		)
		if h != uintptr(syscall.InvalidHandle) {
			activePipe = syscall.Handle(h)
			break
		}
		if err == syscall.ERROR_ACCESS_DENIED {
			return // Канал уже создан
		}
		time.Sleep(100 * time.Millisecond)
	}

	buf := make([]byte, 16)
	for {
		// Ожидаем подключения (PIPE_NOWAIT)
		for {
			r1, _, err := connectPipe.Call(uintptr(activePipe), 0)
			if r1 != 0 {
				break
			}
			if err == ERROR_PIPE_CONNECTED {
				break
			}
			time.Sleep(10 * time.Millisecond)
		}

		pipeConnected.Store(true)
		eventSeq.Store(0)
		handshakeDone := false

		for pipeConnected.Load() {
			n, err := syscall.Read(activePipe, buf)
			if err != nil {
				if err == ERROR_NO_DATA {
					time.Sleep(10 * time.Millisecond)
					continue
				}
				pipeConnected.Store(false)
				break
			}
			if n != 16 {
				pipeConnected.Store(false)
				break
			}

			ver := binary.LittleEndian.Uint32(buf[0:4])
			kind := binary.LittleEndian.Uint32(buf[4:8])
			id := binary.LittleEndian.Uint32(buf[8:12])
			value := binary.LittleEndian.Uint32(buf[12:16])

			if ver != version || (!handshakeDone && kind != hello) {
				sendMsg(errorReply, id, 12)
				continue
			}

			if kind == hello {
				handshakeDone = true
				sendMsg(response, id, uint32(pid))
			} else if kind == snapshot {
				sendMsg(response, id, currentMarker.Load())
			} else if kind == windowState {
				sendMsg(response, id, minimized.Load())
			} else if kind == setMarker {
				prev := currentMarker.Swap(value)
				updateWindowTitle(hwnd)
				sendMsg(response, id, prev)
			} else {
				sendMsg(errorReply, id, 13)
			}
		}
		disconnectPipe.Call(uintptr(activePipe))
	}
}

func updateWindowTitle(hwnd uintptr) {
	m := currentMarker.Load()
	title := fmt.Sprintf("PID %d | Marker %d", os.Getpid(), m)
	if m == 0 {
		title = fmt.Sprintf("PID %d | Marker cleared", os.Getpid())
	}
	titlePtr, _ := syscall.UTF16PtrFromString(title)
	setWindowText.Call(hwnd, uintptr(unsafe.Pointer(titlePtr)))
}

func sendMsg(kind, id, value uint32) {
	if !pipeConnected.Load() {
		return
	}
	var data [16]byte
	binary.LittleEndian.PutUint32(data[0:], version)
	binary.LittleEndian.PutUint32(data[4:], kind)
	binary.LittleEndian.PutUint32(data[8:], id)
	binary.LittleEndian.PutUint32(data[12:], value)
	syscall.Write(activePipe, data[:])
}

func pollWindowState(hwnd uintptr) {
	var lastState uint32 = 2 // Неизвестное начальное состояние
	for {
		r1, _, _ := isIconic.Call(hwnd)
		state := uint32(r1)
		if state != lastState {
			lastState = state
			minimized.Store(state)
			if pipeConnected.Load() {
				seq := eventSeq.Add(1)
				sendMsg(windowEvent, seq, state)
			}
		}
		time.Sleep(50 * time.Millisecond)
	}
}

func main() {}