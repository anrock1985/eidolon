package main

import "C"
import "sync/atomic"

var minimized atomic.Uint32
var currentMarker atomic.Uint32

//export Stage0Version
func Stage0Version() C.uint {
	return 1
}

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

func main() {}
