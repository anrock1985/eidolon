package main

import (
	"fmt"
	"syscall"
	"time"
	"unsafe"
)

func waitForWindow(pid int) (uintptr, error) {
	user32 := syscall.NewLazyDLL("user32.dll")
	enumWindows := user32.NewProc("EnumWindows")
	getOwner := user32.NewProc("GetWindowThreadProcessId")
	isVisible := user32.NewProc("IsWindowVisible")
	var window uintptr
	callback := syscall.NewCallback(func(handle, _ uintptr) uintptr {
		var owner uint32
		thread, _, _ := getOwner.Call(handle, uintptr(unsafe.Pointer(&owner)))
		if thread != 0 && owner == uint32(pid) {
			visible, _, _ := isVisible.Call(handle)
			if visible != 0 {
				window = handle
				return 0
			}
		}
		return 1
	})

	deadline := time.Now().Add(30 * time.Second)
	for time.Now().Before(deadline) {
		enumWindows.Call(callback, 0)
		if window != 0 {
			return window, nil
		}
		time.Sleep(100 * time.Millisecond)
	}
	return 0, fmt.Errorf("ERR-IG-006: за 30 секунд не появилось видимое окно процесса %d", pid)
}
