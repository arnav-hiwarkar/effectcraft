// Optional standalone Linux FAV1 peer. No FFmpeg headers, libraries or
// executable enter the application build. See docs/tessera/ffmpeg.md.
#include <errno.h>
#include <stdint.h>
#include <sys/types.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#include <libavcodec/avcodec.h>
#include <libavutil/dict.h>
#include <libavutil/error.h>
#include <libavutil/frame.h>

enum { W = 2, H, NUM, DEN, COUNT, KBPS, GOP, THREADS, WORDS };
enum { RELEASE = 0, PACKET = 1, END = 2, MAX_BYTES = 16 << 20 };

static int transfer(uint8_t *p, size_t len, int sending) {
    while (len) {
        ssize_t n = sending ? write(1, p, len) : read(1, p, len);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return -1;
        p += n;
        len -= (size_t)n;
    }
    return 0;
}

static int word(uint32_t *v, int sending) {
    uint8_t b[4];
    if (sending) {
        for (unsigned i = 0; i < 4; ++i) b[i] = (uint8_t)(*v >> (8 * i));
        return transfer(b, 4, 1);
    }
    if (transfer(b, 4, 0)) return -1;
    *v = 0;
    for (unsigned i = 0; i < 4; ++i) *v |= (uint32_t)b[i] << (8 * i);
    return 0;
}

static int event(uint32_t kind, uint32_t index) {
    return word(&kind, 1) || word(&index, 1);
}

static int payload(AVPacket *packet, int limit) {
    if (packet->size <= 0 || packet->size > limit || !packet->data) return -1;
    uint32_t len = (uint32_t)packet->size;
    return word(&len, 1) || transfer(packet->data, len, 1);
}

static int valid(const uint32_t *h) {
    return h[0] == 0x31564146 && h[1] == 8 &&
           h[W] >= 64 && h[W] <= 4096 && h[H] >= 64 && h[H] <= 2160 &&
           !((h[W] | h[H]) & 1) && h[DEN] >= 1 && h[DEN] <= 1001 &&
           h[NUM] >= h[DEN] && h[NUM] <= 120 * h[DEN] &&
           h[COUNT] >= 1 && h[COUNT] <= 10000000 &&
           h[KBPS] >= 50 && h[KBPS] <= 100000 &&
           h[GOP] >= 1 && h[GOP] <= 100000 && h[THREADS] >= 1 && h[THREADS] <= 16;
}

static int configure(AVCodecContext *c, const AVCodec *codec, const uint32_t *h) {
    c->width = (int)h[W];
    c->height = (int)h[H];
    c->pix_fmt = AV_PIX_FMT_YUV420P;
    c->time_base = (AVRational){(int)h[DEN], (int)h[NUM]};
    c->framerate = (AVRational){(int)h[NUM], (int)h[DEN]};
    c->thread_count = (int)h[THREADS];
    c->gop_size = (int)h[GOP];
    c->max_b_frames = 0;
    c->rc_buffer_size = (int)h[KBPS] * 1000;
    c->rc_min_rate = c->rc_max_rate = c->bit_rate = c->rc_buffer_size;
    c->color_primaries = AVCOL_PRI_BT709;
    c->color_trc = AVCOL_TRC_BT709;
    c->colorspace = AVCOL_SPC_BT709;
    c->color_range = AVCOL_RANGE_MPEG;

    AVDictionary *opts = NULL;
    int failed = av_dict_set(&opts, "usage", "realtime", 0) < 0 ||
        av_dict_set(&opts, "cpu-used", "8", 0) < 0 ||
        av_dict_set(&opts, "lag-in-frames", "0", 0) < 0 ||
        av_dict_set(&opts, "row-mt", "1", 0) < 0 ||
        av_dict_set_int(&opts, "tile-columns", (h[W] >= 1280) + (h[W] >= 2560), 0) < 0 ||
        av_dict_set(&opts, "aom-params", "color-primaries=bt709:transfer-characteristics=bt709:matrix-coefficients=bt709", 0) < 0 ||
        avcodec_open2(c, codec, &opts) < 0 || av_dict_count(opts) != 0;
    av_dict_free(&opts);
    return failed;
}

// Import into a writable aligned frame. The codec can retain its own reference
// across send_frame. Never let it retain the host's tight, unpadded mapping.
static int import_picture(AVFrame *f, const uint8_t *slot, uint32_t index) {
    uint32_t ranges[6] = {0};
    if (slot) {
        for (int i = 0; i < 6; ++i) if (word(&ranges[i], 0)) return -1;
    }
    if (av_frame_make_writable(f) < 0) return -1;
    for (int i = 0; i < 3; ++i) {
        size_t width = (size_t)f->width >> (i != 0);
        size_t height = (size_t)f->height >> (i != 0);
        size_t bytes = width * height;
        size_t pos = ranges[2 * i];
        size_t left = slot ? ranges[2 * i + 1] : bytes;
        if (pos > bytes || left > bytes - pos || (index < 2 && left != bytes)) return -1;
        while (left) {
            size_t col = pos % width;
            size_t chunk = width - col;
            if (chunk > left) chunk = left;
            uint8_t *dst = f->data[i] + (pos / width) * (size_t)f->linesize[i] + col;
            if (slot) memcpy(dst, slot + pos, chunk);
            else memset(dst, i ? 128 : 96, chunk);
            pos += chunk;
            left -= chunk;
        }
        if (slot) slot += bytes;
    }
    return 0;
}

static AVFrame *picture(const AVCodecContext *c) {
    AVFrame *f = av_frame_alloc();
    if (!f) return NULL;
    f->format = c->pix_fmt;
    f->width = c->width;
    f->height = c->height;
    f->color_primaries = c->color_primaries;
    f->color_trc = c->color_trc;
    f->colorspace = c->colorspace;
    f->color_range = c->color_range;
    if (av_frame_get_buffer(f, 32) < 0) av_frame_free(&f);
    return f;
}

// FAV1 is deliberately narrower than a general codec bridge. Require a
// displayed packet synchronously per input, including in the disposable
// session. Delayed, reordered or split output cannot claim this contract.
static int session(uint32_t *h, const uint8_t *ring, size_t stride, AVPacket *probe) {
    const AVCodec *codec = avcodec_find_encoder_by_name("libaom-av1");
    if (!codec || codec->id != AV_CODEC_ID_AV1) return -1;
    AVCodecContext *c = avcodec_alloc_context3(codec);
    AVFrame *slots[2] = {NULL, NULL};
    AVPacket *p = av_packet_alloc();
    int result = -1;
    if (!c || !p || configure(c, codec, h)) goto done;
    slots[0] = picture(c);
    if (!slots[0]) goto done;
    if (ring) {
        slots[1] = picture(c);
        if (!slots[1]) goto done;
        // Do not accept the job until the live session itself is open.
        for (int i = 0; i < WORDS; ++i) if (word(&h[i], 1)) goto done;
        if (payload(probe, 65536)) goto done;
    }
    uint32_t count = ring ? h[COUNT] : 1;
    for (uint32_t i = 0; i < count; ++i) {
        uint32_t index;
        if (ring && (word(&index, 0) || index != i)) goto done;
        AVFrame *f = slots[i % 2];
        if (import_picture(f, ring ? ring + (i % 2) * stride : NULL, i)) goto done;
        if (ring && event(RELEASE, i)) goto done;
        f->pts = (int64_t)i;
        if (avcodec_send_frame(c, f) < 0 || avcodec_receive_packet(c, p) < 0 ||
            p->pts != i || p->dts != i || (i == 0 && !(p->flags & AV_PKT_FLAG_KEY))) goto done;
        if (ring) {
            if (event(PACKET, i) || payload(p, MAX_BYTES)) goto done;
            av_packet_unref(p);
        }
    }
    // Preserve the probe until the disposable encoder has actually drained.
    AVPacket *tail = av_packet_alloc();
    if (!tail) goto done;
    int clean = avcodec_send_frame(c, NULL) == 0 && avcodec_receive_packet(c, tail) == AVERROR_EOF;
    av_packet_free(&tail);
    if (!clean) goto done;
    if (ring) {
        if (event(END, count)) goto done;
    } else {
        av_packet_move_ref(probe, p);
    }
    result = 0;
done:
    av_packet_free(&p);
    av_frame_free(&slots[0]);
    av_frame_free(&slots[1]);
    avcodec_free_context(&c);
    return result;
}

int main(void) {
    uint32_t h[WORDS];
    for (int i = 0; i < WORDS; ++i) if (word(&h[i], 0)) return 1;
    if (!valid(h)) return 1;
    size_t stride = (size_t)h[W] * h[H] * 3 / 2;
    struct stat st;
    if (fstat(0, &st) || !S_ISREG(st.st_mode) || st.st_size != (off_t)(2 * stride)) return 1;
    void *ring = mmap(NULL, 2 * stride, PROT_READ, MAP_SHARED, 0, 0);
    if (ring == MAP_FAILED) return 1;
    AVPacket *probe = av_packet_alloc();
    int failed = !probe || session(h, NULL, stride, probe) || session(h, ring, stride, probe);
    av_packet_free(&probe);
    munmap(ring, 2 * stride);
    return failed;
}
