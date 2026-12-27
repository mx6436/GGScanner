#ifndef GOODSCANNER_GAMESCOPE_PIPEWIRE_H
#define GOODSCANNER_GAMESCOPE_PIPEWIRE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct gs_capture;

/* Create a capture object for a gamescope PipeWire Video/Source node. */
struct gs_capture *gs_capture_create(uint32_t node_id);

/* Connect, negotiate the stream format and return the negotiated frame size. */
int gs_capture_init(struct gs_capture *cap, int *width, int *height);

/* Capture the latest frame as packed RGB24. The caller frees *out_rgb with
 * gs_capture_free_frame. Returns 0 for a fresh frame, 1 when the previous
 * frame was returned after a producer timeout, and a negative value on error. */
int gs_capture_frame(struct gs_capture *cap, uint8_t **out_rgb, int *width, int *height);

void gs_capture_free_frame(uint8_t *rgb);
void gs_capture_destroy(struct gs_capture *cap);
const char *gs_capture_last_error(const struct gs_capture *cap);

#ifdef __cplusplus
}
#endif

#endif
