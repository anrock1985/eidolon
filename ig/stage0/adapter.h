#ifndef IG_STAGE0_ADAPTER_H
#define IG_STAGE0_ADAPTER_H

#include <stdint.h>

#define STAGE0_ABI_VERSION 1

// The host issues commands and publishes window state on its UI thread.
uint32_t Stage0Version(void);
uint32_t Stage0SetMarker(uint32_t marker);
uint32_t Stage0Marker(void);
uint32_t Stage0ObserveWindow(uint32_t minimized);
uint32_t Stage0Snapshot(void);

#endif
