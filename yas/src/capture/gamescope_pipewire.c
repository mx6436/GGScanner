// Direct port of MaaFramework's LinuxControlUnit PipeWireScreencap, reduced to
// what the GGScanner gamescope controller needs: session-daemon node capture,
// RGB24 output, DMA-BUF and MemFd buffers.

#include "gamescope_pipewire.h"

#include <errno.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>

#include <drm/drm_fourcc.h>
#include <linux/dma-buf.h>

#include <pipewire/pipewire.h>
#include <pipewire/stream.h>
#include <pipewire/thread-loop.h>
#include <spa/param/buffers.h>
#include <spa/param/video/format-utils.h>
#include <spa/param/video/raw.h>
#include <spa/pod/builder.h>
#include <spa/pod/iter.h>

struct gs_capture {
    struct pw_thread_loop *thread_loop;
    struct pw_context *context;
    struct pw_core *core;
    struct pw_stream *stream;
    struct spa_hook core_hook;
    struct spa_hook stream_hook;

    bool connected;
    bool frame_wanted;
    int frame_timeout_count;
    int frame_width;
    int frame_height;
    enum spa_video_format frame_format;

    uint8_t *latest_rgb;
    int latest_width;
    int latest_height;

    char last_error[256];
};

struct spa_format_info {
    enum spa_video_format format;
    int channels;
    bool bgr_order;
};

static const struct spa_format_info k_spa_format_table[] = {
    { SPA_VIDEO_FORMAT_BGRA, 4, true },
    { SPA_VIDEO_FORMAT_BGRx, 4, true },
    { SPA_VIDEO_FORMAT_RGBA, 4, false },
    { SPA_VIDEO_FORMAT_RGBx, 4, false },
    { SPA_VIDEO_FORMAT_RGB, 3, false },
    { SPA_VIDEO_FORMAT_BGR, 3, true },
    { SPA_VIDEO_FORMAT_YUY2, 2, false },
};

static const struct spa_format_info *spa_format_info(enum spa_video_format format)
{
    for (size_t i = 0; i < sizeof(k_spa_format_table) / sizeof(k_spa_format_table[0]); ++i) {
        if (k_spa_format_table[i].format == format) {
            return &k_spa_format_table[i];
        }
    }
    return NULL;
}

static void gs_set_error(struct gs_capture *cap, const char *fmt, ...)
{
    if (!cap || !fmt) {
        return;
    }
    va_list args;
    va_start(args, fmt);
    vsnprintf(cap->last_error, sizeof(cap->last_error), fmt, args);
    va_end(args);
}

static void parse_video_format(
    const struct spa_pod *param,
    uint32_t *width,
    uint32_t *height,
    enum spa_video_format *format)
{
    struct spa_video_info info;
    if (spa_format_parse(param, &info.media_type, &info.media_subtype) == 0
        && info.media_type == SPA_MEDIA_TYPE_video
        && info.media_subtype == SPA_MEDIA_SUBTYPE_raw
        && spa_format_video_raw_parse(param, &info.info.raw) == 0) {
        *width = info.info.raw.size.width;
        *height = info.info.raw.size.height;
        *format = (enum spa_video_format)info.info.raw.format;
    }

    if (*width > 0 && *height > 0 && *format != SPA_VIDEO_FORMAT_UNKNOWN) {
        return;
    }

    // gamescope wraps its fixed Format pod in Choice(None); spa_format_video_raw_parse
    // rejects that, so take the first choice value manually.
    const struct spa_pod_prop *prop;
    SPA_POD_OBJECT_FOREACH((struct spa_pod_object *)param, prop)
    {
        const struct spa_pod *val = &prop->value;
        if (prop->key == SPA_FORMAT_VIDEO_size) {
            if (spa_pod_is_choice(val)) {
                if (SPA_POD_CHOICE_VALUE_TYPE(val) == SPA_TYPE_Rectangle) {
                    const struct spa_rectangle *rect =
                        (const struct spa_rectangle *)SPA_POD_CHOICE_VALUES(val);
                    if (rect->width > 0 && rect->height > 0) {
                        *width = rect->width;
                        *height = rect->height;
                    }
                }
            } else if (spa_pod_is_rectangle(val)) {
                const struct spa_rectangle *rect = (const struct spa_rectangle *)SPA_POD_BODY(val);
                if (rect->width > 0 && rect->height > 0) {
                    *width = rect->width;
                    *height = rect->height;
                }
            }
        } else if (prop->key == SPA_FORMAT_VIDEO_format) {
            if (spa_pod_is_choice(val)) {
                if (SPA_POD_CHOICE_VALUE_TYPE(val) == SPA_TYPE_Id) {
                    *format = (enum spa_video_format)(*(const uint32_t *)SPA_POD_CHOICE_VALUES(val));
                }
            } else if (spa_pod_is_id(val)) {
                *format = (enum spa_video_format)(*(const uint32_t *)SPA_POD_BODY(val));
            }
        }
    }
}

static bool dma_buf_sync_access(int fd, bool start)
{
    struct dma_buf_sync sync = {
        .flags = DMA_BUF_SYNC_READ | (start ? DMA_BUF_SYNC_START : DMA_BUF_SYNC_END),
    };
    return ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync) == 0;
}

static bool copy_raw_frame(struct gs_capture *cap, const struct spa_buffer *spa_buf)
{
    const struct spa_format_info *fmt = spa_format_info(cap->frame_format);
    if (!fmt || cap->frame_width <= 0 || cap->frame_height <= 0 || spa_buf->n_datas < 1) {
        return false;
    }

    const struct spa_data *data = &spa_buf->datas[0];
    const int row_bytes = cap->frame_width * fmt->channels;
    uint32_t stride = data->chunk ? data->chunk->stride : 0;
    if (stride == 0) {
        stride = (uint32_t)row_bytes;
    }

    void *mapped = data->data;
    int map_fd = -1;
    size_t map_size = 0;
    bool synced = false;

    if (!mapped) {
        if (data->type == SPA_DATA_MemFd && data->fd >= 0) {
            map_size = data->maxsize > 0 ? data->maxsize
                                         : (data->chunk ? data->chunk->size : 0);
            if (map_size > 0) {
                void *p = mmap(NULL, map_size, PROT_READ, MAP_PRIVATE, data->fd, 0);
                if (p != MAP_FAILED) {
                    mapped = p;
                    map_fd = data->fd;
                }
            }
        } else if (data->type == SPA_DATA_DmaBuf && data->fd >= 0) {
            map_size = (size_t)stride * (size_t)cap->frame_height;
            void *p = mmap(NULL, map_size, PROT_READ, MAP_SHARED, data->fd, 0);
            if (p != MAP_FAILED) {
                mapped = p;
                map_fd = data->fd;
                synced = dma_buf_sync_access(data->fd, true);
            }
        }
    }

    if (!mapped) {
        gs_set_error(cap, "cannot map PipeWire buffer (type=%u, errno=%d)", data->type, errno);
        return false;
    }

    const size_t out_size = (size_t)cap->frame_width * (size_t)cap->frame_height * 3u;
    if (!cap->latest_rgb) {
        cap->latest_rgb = (uint8_t *)malloc(out_size);
    }
    if (!cap->latest_rgb) {
        if (map_fd >= 0) {
            if (synced) {
                dma_buf_sync_access(map_fd, false);
            }
            munmap(mapped, map_size);
        }
        gs_set_error(cap, "out of memory allocating frame buffer");
        return false;
    }
    cap->latest_width = cap->frame_width;
    cap->latest_height = cap->frame_height;

    const uint8_t *src = (const uint8_t *)mapped;
    uint8_t *dst = cap->latest_rgb;

    if (fmt->format == SPA_VIDEO_FORMAT_YUY2) {
        const int w = cap->frame_width;
        const int h = cap->frame_height;
        for (int y = 0; y < h; ++y) {
            const uint8_t *row = src + (size_t)y * stride;
            uint8_t *out = dst + (size_t)y * (size_t)w * 3u;
            for (int x = 0; x < w; x += 2) {
                int y0 = row[0];
                int u = row[1] - 128;
                int y1 = row[2];
                int v = row[3] - 128;
                int c0 = y0 + ((298 * v + 128) >> 8);
                int c1 = y0 - ((100 * u + 100 * v + 128) >> 8);
                int c2 = y0 + ((516 * u + 128) >> 8);
                out[0] = (uint8_t)(c0 < 0 ? 0 : c0 > 255 ? 255 : c0);
                out[1] = (uint8_t)(c1 < 0 ? 0 : c1 > 255 ? 255 : c1);
                out[2] = (uint8_t)(c2 < 0 ? 0 : c2 > 255 ? 255 : c2);
                int c0b = y1 + ((298 * v + 128) >> 8);
                int c1b = y1 - ((100 * u + 100 * v + 128) >> 8);
                int c2b = y1 + ((516 * u + 128) >> 8);
                out[3] = (uint8_t)(c0b < 0 ? 0 : c0b > 255 ? 255 : c0b);
                out[4] = (uint8_t)(c1b < 0 ? 0 : c1b > 255 ? 255 : c1b);
                out[5] = (uint8_t)(c2b < 0 ? 0 : c2b > 255 ? 255 : c2b);
                row += 4;
                out += 6;
            }
        }
    } else {
        for (int y = 0; y < cap->frame_height; ++y) {
            const uint8_t *row = src + (size_t)y * stride;
            uint8_t *out = dst + (size_t)y * (size_t)cap->frame_width * 3u;
            if (fmt->channels == 4) {
                for (int x = 0; x < cap->frame_width; ++x) {
                    const uint8_t *px = row + (size_t)x * 4u;
                    out[0] = fmt->bgr_order ? px[2] : px[0];
                    out[1] = px[1];
                    out[2] = fmt->bgr_order ? px[0] : px[2];
                    out += 3;
                }
            } else if (fmt->bgr_order) {
                for (int x = 0; x < cap->frame_width; ++x) {
                    const uint8_t *px = row + (size_t)x * 3u;
                    out[0] = px[2];
                    out[1] = px[1];
                    out[2] = px[0];
                    out += 3;
                }
            } else {
                memcpy(out, row, (size_t)cap->frame_width * 3u);
            }
        }
    }

    if (map_fd >= 0) {
        if (synced) {
            dma_buf_sync_access(map_fd, false);
        }
        munmap(mapped, map_size);
    }
    return true;
}

static bool wait_until(struct gs_capture *cap, int timeout_sec, bool (*pred)(const struct gs_capture *))
{
    struct timespec start;
    clock_gettime(CLOCK_MONOTONIC, &start);
    while (!pred(cap)) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        long elapsed = (now.tv_sec - start.tv_sec);
        if (elapsed >= timeout_sec) {
            return pred(cap);
        }
        int remain = timeout_sec - (int)elapsed;
        if (remain < 1) {
            remain = 1;
        }
        if (pw_thread_loop_timed_wait(cap->thread_loop, remain) < 0) {
            return pred(cap);
        }
    }
    return true;
}

static bool negotiated(const struct gs_capture *cap)
{
    return cap->frame_width > 0 && cap->frame_height > 0;
}

static bool frame_arrived(const struct gs_capture *cap)
{
    return !cap->frame_wanted;
}

static void on_core_error(void *data, uint32_t id, int seq, int res, const char *message)
{
    struct gs_capture *cap = (struct gs_capture *)data;
    if (id == PW_ID_CORE && res == -EPIPE) {
        cap->connected = false;
        gs_set_error(cap, "PipeWire core disconnected");
    }
    fprintf(stderr, "[gamescope-pw] core error id=%u seq=%d res=%d msg=%s\n",
            id, seq, res, message ? message : "(none)");
}

static void on_stream_state_changed(
    void *data,
    enum pw_stream_state old_state,
    enum pw_stream_state new_state,
    const char *error)
{
    struct gs_capture *cap = (struct gs_capture *)data;
    (void)old_state;
    if (new_state == PW_STREAM_STATE_ERROR) {
        cap->connected = false;
        gs_set_error(cap, "PipeWire stream error: %s", error ? error : "(unknown)");
    } else if (new_state == PW_STREAM_STATE_UNCONNECTED) {
        cap->connected = false;
        gs_set_error(cap, "PipeWire stream disconnected");
    }
}

static void on_stream_param_changed(void *data, uint32_t id, const struct spa_pod *param)
{
    struct gs_capture *cap = (struct gs_capture *)data;
    if (!param || id != SPA_PARAM_Format) {
        return;
    }

    uint32_t width = 0;
    uint32_t height = 0;
    enum spa_video_format format = SPA_VIDEO_FORMAT_UNKNOWN;
    parse_video_format(param, &width, &height, &format);

    if (!spa_format_info(format)) {
        gs_set_error(cap, "unsupported negotiated video format %d", (int)format);
        return;
    }
    if (width == 0 || height == 0) {
        gs_set_error(cap, "format negotiation did not include a valid frame size");
        return;
    }

    cap->frame_width = (int)width;
    cap->frame_height = (int)height;
    cap->frame_format = format;
    pw_thread_loop_signal(cap->thread_loop, false);
}

static void on_stream_process(void *data)
{
    struct gs_capture *cap = (struct gs_capture *)data;

    struct pw_buffer *latest = NULL;
    while (true) {
        struct pw_buffer *buf = pw_stream_dequeue_buffer(cap->stream);
        if (!buf) {
            break;
        }
        if (latest) {
            pw_stream_queue_buffer(cap->stream, latest);
        }
        latest = buf;
    }
    if (!latest) {
        return;
    }

    struct spa_buffer *spa_buf = latest->buffer;
    if (!spa_buf || spa_buf->n_datas < 1) {
        pw_stream_queue_buffer(cap->stream, latest);
        return;
    }

    if (cap->frame_wanted && copy_raw_frame(cap, spa_buf)) {
        cap->frame_wanted = false;
        pw_thread_loop_signal(cap->thread_loop, false);
    }

    pw_stream_queue_buffer(cap->stream, latest);
}

static const struct spa_pod *make_video_format_pod(struct spa_pod_builder *b, bool with_modifier)
{
    const struct spa_rectangle def_rect = { 1280, 720 };
    const struct spa_rectangle min_rect = { 1, 1 };
    const struct spa_rectangle max_rect = { 4096, 4096 };
    const struct spa_fraction def_fps = { 30, 1 };
    const struct spa_fraction min_fps = { 0, 1 };
    const struct spa_fraction max_fps = { 1000, 1 };

    struct spa_pod_frame frame;
    spa_pod_builder_push_object(b, &frame, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat);
    spa_pod_builder_add(
        b,
        SPA_FORMAT_mediaType,
        SPA_POD_Id(SPA_MEDIA_TYPE_video),
        SPA_FORMAT_mediaSubtype,
        SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw),
        SPA_FORMAT_VIDEO_format,
        SPA_POD_CHOICE_ENUM_Id(
            7,
            SPA_VIDEO_FORMAT_RGB,
            SPA_VIDEO_FORMAT_RGBA,
            SPA_VIDEO_FORMAT_RGBx,
            SPA_VIDEO_FORMAT_BGR,
            SPA_VIDEO_FORMAT_BGRA,
            SPA_VIDEO_FORMAT_BGRx,
            SPA_VIDEO_FORMAT_YUY2),
        SPA_FORMAT_VIDEO_size,
        SPA_POD_CHOICE_RANGE_Rectangle(&def_rect, &min_rect, &max_rect),
        SPA_FORMAT_VIDEO_framerate,
        SPA_POD_CHOICE_RANGE_Fraction(&def_fps, &min_fps, &max_fps),
        0);
    if (with_modifier) {
        spa_pod_builder_add(b, SPA_FORMAT_VIDEO_modifier, SPA_POD_Long(DRM_FORMAT_MOD_LINEAR), 0);
    }
    return (const struct spa_pod *)spa_pod_builder_pop(b, &frame);
}

static void close_internal(struct gs_capture *cap)
{
    if (cap->thread_loop) {
        pw_thread_loop_stop(cap->thread_loop);
    }
    if (cap->stream) {
        spa_hook_remove(&cap->stream_hook);
        pw_stream_destroy(cap->stream);
        cap->stream = NULL;
    }
    if (cap->core) {
        spa_hook_remove(&cap->core_hook);
        pw_core_disconnect(cap->core);
        cap->core = NULL;
    }
    if (cap->context) {
        pw_context_destroy(cap->context);
        cap->context = NULL;
    }
    if (cap->thread_loop) {
        pw_thread_loop_destroy(cap->thread_loop);
        cap->thread_loop = NULL;
    }
    free(cap->latest_rgb);
    cap->latest_rgb = NULL;
    cap->latest_width = 0;
    cap->latest_height = 0;
    cap->connected = false;
    cap->frame_wanted = false;
    cap->frame_timeout_count = 0;
    cap->frame_width = 0;
    cap->frame_height = 0;
    cap->frame_format = SPA_VIDEO_FORMAT_UNKNOWN;
}

struct gs_capture *gs_capture_create(uint32_t node_id)
{
    struct gs_capture *cap = (struct gs_capture *)calloc(1, sizeof(*cap));
    if (!cap) {
        return NULL;
    }
    cap->frame_format = SPA_VIDEO_FORMAT_UNKNOWN;
    pw_init(NULL, NULL);

    cap->thread_loop = pw_thread_loop_new("GGScannerGamescopeCapturer", NULL);
    if (!cap->thread_loop) {
        gs_set_error(cap, "failed to create PipeWire thread loop");
        gs_capture_destroy(cap);
        return NULL;
    }

    struct pw_loop *loop = pw_thread_loop_get_loop(cap->thread_loop);
    cap->context = pw_context_new(loop, NULL, 0);
    if (!cap->context) {
        gs_set_error(cap, "failed to create PipeWire context");
        gs_capture_destroy(cap);
        return NULL;
    }

    cap->core = pw_context_connect(cap->context, NULL, 0);
    if (!cap->core) {
        gs_set_error(cap, "failed to connect to the session PipeWire daemon");
        gs_capture_destroy(cap);
        return NULL;
    }

    static const struct pw_core_events core_events = {
        .version = PW_VERSION_CORE_EVENTS,
        .error = on_core_error,
    };
    spa_zero(cap->core_hook);
    pw_core_add_listener(cap->core, &cap->core_hook, &core_events, cap);

    struct pw_properties *props = pw_properties_new(
        PW_KEY_MEDIA_TYPE, "Video",
        PW_KEY_MEDIA_CATEGORY, "Capture",
        PW_KEY_MEDIA_ROLE, "Screen",
        NULL);
    cap->stream = pw_stream_new(cap->core, "GGScanner Gamescope Capture", props);
    if (!cap->stream) {
        gs_set_error(cap, "failed to create PipeWire stream: %s", strerror(errno));
        gs_capture_destroy(cap);
        return NULL;
    }

    static const struct pw_stream_events stream_events = {
        .version = PW_VERSION_STREAM_EVENTS,
        .state_changed = on_stream_state_changed,
        .param_changed = on_stream_param_changed,
        .process = on_stream_process,
    };
    spa_zero(cap->stream_hook);
    pw_stream_add_listener(cap->stream, &cap->stream_hook, &stream_events, cap);

    uint8_t buffer[4096];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buffer, sizeof(buffer));
    const struct spa_pod *fmt_dmabuf = make_video_format_pod(&b, true);
    const struct spa_pod *fmt_shm = make_video_format_pod(&b, false);
    int32_t data_types = (1 << SPA_DATA_MemFd) | (1 << SPA_DATA_DmaBuf);
    const struct spa_pod *buf_pod = (const struct spa_pod *)spa_pod_builder_add_object(
        &b,
        SPA_TYPE_OBJECT_ParamBuffers,
        SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_dataType,
        SPA_POD_CHOICE_FLAGS_Int(data_types),
        0);
    const struct spa_pod *params[3] = { fmt_dmabuf, fmt_shm, buf_pod };

    enum pw_stream_flags flags = PW_STREAM_FLAG_AUTOCONNECT
        | PW_STREAM_FLAG_DONT_RECONNECT
        | PW_STREAM_FLAG_MAP_BUFFERS;

    if (pw_thread_loop_start(cap->thread_loop) < 0) {
        gs_set_error(cap, "failed to start PipeWire thread loop");
        gs_capture_destroy(cap);
        return NULL;
    }

    int ret = 0;
    pw_thread_loop_lock(cap->thread_loop);
    ret = pw_stream_connect(cap->stream, PW_DIRECTION_INPUT, node_id, flags, params, 3);
    if (ret < 0) {
        pw_thread_loop_unlock(cap->thread_loop);
        gs_set_error(cap, "failed to connect PipeWire stream to node %u", node_id);
        gs_capture_destroy(cap);
        return NULL;
    }
    bool ok = wait_until(cap, 3, negotiated);
    pw_thread_loop_unlock(cap->thread_loop);
    if (!ok) {
        gs_set_error(cap, "PipeWire format negotiation timed out for node %u", node_id);
        gs_capture_destroy(cap);
        return NULL;
    }
    cap->connected = true;
    return cap;
}

int gs_capture_init(struct gs_capture *cap, int *width, int *height)
{
    if (!cap || !cap->connected) {
        return -1;
    }
    if (width) {
        *width = cap->frame_width;
    }
    if (height) {
        *height = cap->frame_height;
    }
    return 0;
}

int gs_capture_frame(struct gs_capture *cap, uint8_t **out_rgb, int *width, int *height)
{
    if (!cap || !out_rgb || !width || !height) {
        return -1;
    }
    *out_rgb = NULL;
    *width = 0;
    *height = 0;
    if (!cap->connected) {
        return -4;
    }

    pw_thread_loop_lock(cap->thread_loop);
    pw_stream_set_active(cap->stream, true);

    cap->frame_wanted = true;
    bool arrived = wait_until(cap, 3, frame_arrived);
    int result = 0;
    if (!arrived) {
        cap->frame_wanted = false;
        if (!cap->connected) {
            gs_set_error(cap, "PipeWire connection lost while waiting for a frame");
            pw_thread_loop_unlock(cap->thread_loop);
            return -4;
        }
        ++cap->frame_timeout_count;
        if (!cap->latest_rgb) {
            gs_set_error(cap, "timeout waiting for PipeWire frame");
            pw_thread_loop_unlock(cap->thread_loop);
            return -3;
        }
        if (cap->frame_timeout_count > 3) {
            gs_set_error(cap, "PipeWire producer appears dead after %d timeouts",
                         cap->frame_timeout_count);
            pw_thread_loop_unlock(cap->thread_loop);
            return -5;
        }
        result = 1;
    } else {
        cap->frame_timeout_count = 0;
    }

    if (!cap->latest_rgb || cap->latest_width <= 0 || cap->latest_height <= 0) {
        gs_set_error(cap, "no PipeWire frame available");
        pw_thread_loop_unlock(cap->thread_loop);
        return -3;
    }

    size_t size = (size_t)cap->latest_width * (size_t)cap->latest_height * 3u;
    uint8_t *copy = (uint8_t *)malloc(size);
    if (!copy) {
        gs_set_error(cap, "out of memory copying frame");
        pw_thread_loop_unlock(cap->thread_loop);
        return -6;
    }
    memcpy(copy, cap->latest_rgb, size);
    *out_rgb = copy;
    *width = cap->latest_width;
    *height = cap->latest_height;
    pw_thread_loop_unlock(cap->thread_loop);
    return result;
}

void gs_capture_free_frame(uint8_t *rgb)
{
    free(rgb);
}

void gs_capture_destroy(struct gs_capture *cap)
{
    if (!cap) {
        return;
    }
    close_internal(cap);
    free(cap);
}

const char *gs_capture_last_error(const struct gs_capture *cap)
{
    if (!cap) {
        return "capture is null";
    }
    return cap->last_error[0] ? cap->last_error : "unknown PipeWire error";
}
