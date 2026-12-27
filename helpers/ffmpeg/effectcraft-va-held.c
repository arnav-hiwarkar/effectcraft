// Optional Linux peer. The parent supplies one already fenced linear DMA-BUF
// on fd 0, keeps it immutable, and reaps us before releasing it. No CPU map.
#define _FILE_OFFSET_BITS 64
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <libavcodec/avcodec.h>
#include <libavutil/avutil.h>
#include <libavutil/dict.h>
#include <libavutil/frame.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_drm.h>

enum { NODE, W, H, DEPTH, Y_PITCH, UV_PITCH, UV_START, NUM, DEN, COUNT, KBPS, FIELDS };
enum { MAX_GROUP = 64 << 20, MAX_PACKET = 16 << 20 };

static int number(const char *s, int max) {
    char *end;
    if (*s < '0' || *s > '9') return -1;
    errno = 0;
    long v = strtol(s, &end, 10);
    return errno || *end || v < 0 || v > max ? -1 : (int)v;
}

static int word(uint32_t v) {
    uint8_t bytes[4] = {v, v >> 8, v >> 16, v >> 24};
    return fwrite(bytes, 1, 4, stdout) == 4;
}

static AVBufferRef *frames(enum AVHWDeviceType api, const char *node, int *a) {
    AVBufferRef *device = NULL;
    if (av_hwdevice_ctx_create(&device, api, node, NULL, 0) < 0) return NULL;
    AVBufferRef *ref = av_hwframe_ctx_alloc(device);
    av_buffer_unref(&device);
    if (!ref) return NULL;
    AVHWFramesContext *ctx = (AVHWFramesContext *)ref->data;
    ctx->format = api == AV_HWDEVICE_TYPE_DRM ? AV_PIX_FMT_DRM_PRIME : AV_PIX_FMT_VAAPI;
    ctx->sw_format = a[DEPTH] == 8 ? AV_PIX_FMT_NV12 : AV_PIX_FMT_P010LE;
    ctx->width = a[W];
    ctx->height = a[H];
    if (av_hwframe_ctx_init(ref) < 0) av_buffer_unref(&ref);
    return ref;
}

static int import_surface(AVFrame *src, AVFrame *dst, int *a, const char *node) {
    off_t bytes = lseek(STDIN_FILENO, 0, SEEK_END);
    if (bytes < a[UV_START] + (int64_t)a[UV_PITCH] * (a[H] / 2) ||
        (uint64_t)bytes > SIZE_MAX || lseek(STDIN_FILENO, 0, SEEK_SET) < 0) return 0;
    src->hw_frames_ctx = frames(AV_HWDEVICE_TYPE_DRM, node, a);
    dst->hw_frames_ctx = frames(AV_HWDEVICE_TYPE_VAAPI, node, a);
    src->buf[0] = av_buffer_allocz(sizeof(AVDRMFrameDescriptor));
    if (!src->hw_frames_ctx || !dst->hw_frames_ctx || !src->buf[0]) return 0;
    src->width = a[W];
    src->height = a[H];
    src->format = AV_PIX_FMT_DRM_PRIME;
    src->data[0] = src->buf[0]->data;
    AVDRMFrameDescriptor *desc = (AVDRMFrameDescriptor *)src->data[0];
    desc->nb_objects = desc->nb_layers = 1;
    desc->objects[0] = (AVDRMObjectDescriptor){ .fd = STDIN_FILENO, .size = (size_t)bytes, .format_modifier = 0 };
    AVDRMLayerDescriptor *layer = &desc->layers[0];
    layer->format = a[DEPTH] == 8 ? MKTAG('N','V','1','2') : MKTAG('P','0','1','0');
    layer->nb_planes = 2;
    layer->planes[0].pitch = a[Y_PITCH];
    layer->planes[1].pitch = a[UV_PITCH];
    layer->planes[1].offset = a[UV_START];
    dst->width = src->width;
    dst->height = src->height;
    dst->format = AV_PIX_FMT_VAAPI;
    return av_hwframe_map(dst, src, AV_HWFRAME_MAP_READ | AV_HWFRAME_MAP_DIRECT) >= 0 &&
           dst->format == AV_PIX_FMT_VAAPI && dst->width == a[W] && dst->height == a[H];
}

// Advice is local to this display ordinal. An all-zero rectangle means none.
static int advise(AVFrame *frame, char **args, int depth) {
    int x = number(args[0], frame->width), y = number(args[1], frame->height);
    int end_x = number(args[2], frame->width), end_y = number(args[3], frame->height);
    if (!(x || y || end_x || end_y)) return 0;
    if (x < 0 || y < 0 || end_x <= x || end_y <= y) return -1;
    AVFrameSideData *data = av_frame_new_side_data(frame, AV_FRAME_DATA_REGIONS_OF_INTEREST, sizeof(AVRegionOfInterest));
    if (!data) return -1;
    AVRegionOfInterest *roi = (AVRegionOfInterest *)data->data;
    *roi = (AVRegionOfInterest){ .self_size = sizeof(*roi), .left = x, .top = y, .right = end_x, .bottom = end_y,
                                .qoffset = { -1, depth == 8 ? 51 : 63 } };
    return 1;
}

static int run(AVCodecContext *c, AVFrame *surface, AVPacket *p, int *a, char **roi) {
    int received = 0, used = 4, advised = 0;
    for (int i = 0; i <= a[COUNT]; ++i) {
        int flush = i == a[COUNT];
        AVFrame *pic = flush ? NULL : av_frame_clone(surface);
        if (!flush) {
            if (!pic) return 0;
            pic->pts = i;
            int added = roi ? advise(pic, roi + i * 4, a[DEPTH]) : 0;
            if (added < 0) { av_frame_free(&pic); return 0; }
            advised += added;
        }
        int rc = avcodec_send_frame(c, pic);
        av_frame_free(&pic);
        if (rc < 0) return 0;
        for (;;) {
            rc = avcodec_receive_packet(c, p);
            if (rc == AVERROR(EAGAIN) && !flush) break;
            if (rc == AVERROR_EOF) return flush && received == a[COUNT] && word(advised) && !fflush(stdout);
            if (rc < 0 || received >= a[COUNT] || p->pts != received || p->dts != received ||
                !!(p->flags & AV_PKT_FLAG_KEY) != (received == 0) || (p->flags & AV_PKT_FLAG_CORRUPT) ||
                p->size <= 0 || p->size > MAX_PACKET || p->size + 4 > MAX_GROUP - used ||
                !word(p->size) || fwrite(p->data, 1, p->size, stdout) != (size_t)p->size) return 0;
            used += p->size + 4;
            ++received;
            av_packet_unref(p);
        }
    }
    return 0;
}

int main(int argc, char **argv) {
    int a[FIELDS], ret = 3;
    const int max[FIELDS] = {255, 8192, 8192, 10, 65536, 65536, 1 << 30, 1000000, 1000000, 240, 1000000};
    if (argc < 2 + FIELDS || strcmp(argv[1], "ECVA1")) return 2;
    for (int i = 0; i < FIELDS; ++i)
        if ((a[i] = number(argv[i+2], max[i])) <= 0) return 2;
    int unit = a[DEPTH] == 8 ? 1 : 2;
    if (a[NODE] < 128 || (a[DEPTH] != 8 && a[DEPTH] != 10) || a[W] % 2 || a[H] % 2 ||
        a[Y_PITCH] < a[W]*unit || a[UV_PITCH] < a[W]*unit || a[UV_START] < a[H]*a[Y_PITCH] ||
        a[Y_PITCH] % unit || a[UV_PITCH] % unit || a[UV_START] % unit ||
        (argc != 2 + FIELDS && argc != 2 + FIELDS + 4*a[COUNT])) return 2;
    char node[48];
    snprintf(node, sizeof(node), "/dev/dri/renderD%d", a[NODE]);
    AVFrame *src = av_frame_alloc(), *surface = av_frame_alloc();
    AVPacket *p = av_packet_alloc();
    const AVCodec *encoder = avcodec_find_encoder_by_name("hevc_vaapi");
    AVCodecContext *c = encoder ? avcodec_alloc_context3(encoder) : NULL;
    AVDictionary *opts = NULL;
    if (!src || !surface || !p || !c || !import_surface(src, surface, a, node)) goto done;
    ret = 4;
    c->width = a[W];
    c->height = a[H];
    c->pix_fmt = AV_PIX_FMT_VAAPI;
    c->hw_frames_ctx = av_buffer_ref(surface->hw_frames_ctx);
    c->time_base = (AVRational){a[DEN], a[NUM]};
    c->framerate = (AVRational){a[NUM], a[DEN]};
    c->max_b_frames = 0;
    c->gop_size = a[COUNT];
    c->bit_rate = a[KBPS] * 1000;
    c->rc_max_rate = c->rc_buffer_size = a[KBPS] * 2000;
    c->color_range = surface->color_range = AVCOL_RANGE_MPEG;
    c->color_primaries = surface->color_primaries = AVCOL_PRI_BT709;
    c->colorspace = surface->colorspace = AVCOL_SPC_BT709;
    c->color_trc = surface->color_trc = AVCOL_TRC_BT709;
    if (!c->hw_frames_ctx || av_dict_set(&opts, "rc_mode", "VBR", 0) < 0 ||
        av_dict_set(&opts, "profile", unit == 1 ? "main" : "main10", 0) < 0 ||
        avcodec_open2(c, encoder, &opts) < 0 || av_dict_count(opts) || c->max_b_frames) goto done;
    ret = run(c, surface, p, a, argc == 2 + FIELDS ? NULL : argv + 2 + FIELDS) ? 0 : 5;
done:
    av_dict_free(&opts);
    av_packet_free(&p);
    avcodec_free_context(&c);
    av_frame_free(&surface);
    av_frame_free(&src);
    return ret;
}
