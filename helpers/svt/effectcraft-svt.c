// SPDX-License-Identifier: MIT OR Apache-2.0
// Operator-built Linux sidecar only. No codec objects in the app or its build.
// Protocol and resource limits are mirrored in host/hardware/software/svt.rs.
#ifdef SVT_TEST_VQ
#define _GNU_SOURCE
#include <sched.h>
#else
#define _POSIX_C_SOURCE 200809L
#endif
#include <EbSvtAv1Enc.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#if SVT_AV1_VERSION_MAJOR != 4 || SVT_AV1_VERSION_MINOR != 0 || SVT_AV1_VERSION_PATCHLEVEL != 0
#error This experiment targets the SVT-AV1 4.0.0 API
#endif

enum { MAGIC, PRESET, WIDTH, HEIGHT, NUM, DEN, FRAMES, KBPS, KEYINT, LEVEL, WORDS };
enum { CONSUMED, PACKET, END };
static uint32_t plan[WORDS];
static int wire;
static EbComponentType *encoder;

// A failed peer must never report a clean drain. Process exit also cancels a
// sibling blocked in a codec call. The host owns all publication decisions.
static void require(int condition) {
    if (!condition) _exit(1);
}

static void send_bytes(const uint8_t *p, size_t n) {
    while (n) {
        ssize_t k = write(wire, p, n);
        if (k < 0 && errno == EINTR) continue;
        require(k > 0);
        p += k;
        n -= (size_t)k;
    }
}

// The caller owns the wire until the entire reply has been written. Keep
// the SDK buffer borrowed through any short write, including a split word.
static void reply(const uint32_t *words, size_t count, uint8_t *payload, size_t length) {
    uint8_t header[4 * (WORDS + 1)];
    require(count && count <= WORDS + 1);
    for (size_t i = 0; i < count; ++i) {
        for (unsigned j = 0; j < 4; ++j) header[4 * i + j] = (uint8_t)(words[i] >> (8 * j));
    }
    size_t bytes = count * 4;
    struct iovec parts[] = { { header, bytes }, { payload, length } };
#ifdef SVT_TEST_SPLIT_REPLY
    // Live wire regression only. Offer a prefix to the kernel so the real
    // suffix path must finish a split word or a partly sent SDK buffer.
    if (count == 3 && (words[1] & 1)) {
        parts[1].iov_len = 1;
    } else {
        parts[0].iov_len = 3;
        parts[1].iov_len = 0;
    }
#endif
    ssize_t n;
    do {
        n = writev(wire, parts, length ? 2 : 1);
    } while (n < 0 && errno == EINTR);
    require(n > 0);
    size_t sent = (size_t)n;
    if (sent < bytes) send_bytes(header + sent, bytes - sent);
    size_t body = sent > bytes ? sent - bytes : 0;
    if (body < length) send_bytes(payload + body, length - body);
}

static uint32_t receive_word(void) {
    uint8_t bytes[4];
    size_t n = 0;
    while (n < sizeof bytes) {
        ssize_t k = read(wire, bytes + n, sizeof bytes - n);
        if (k < 0 && errno == EINTR) continue;
        require(k > 0);
        n += (size_t)k;
    }
    uint32_t value = 0;
    for (unsigned i = 0; i < 4; ++i) value |= (uint32_t)bytes[i] << (8 * i);
    return value;
}

static void open_stream(void) {
    const char *version = svt_av1_get_version();
    require(version && (!strcmp(version, "v4.0.0") || !strcmp(version, "4.0.0")));
    EbSvtAv1EncConfiguration cfg = {0};
    require(svt_av1_enc_init_handle(&encoder, &cfg) == EB_ErrorNone);
    cfg.source_width = plan[WIDTH];
    cfg.source_height = plan[HEIGHT];
    cfg.frame_rate_numerator = plan[NUM];
    cfg.frame_rate_denominator = plan[DEN];
    cfg.encoder_bit_depth = 8;
    cfg.encoder_color_format = EB_YUV420;
    cfg.color_primaries = 1;
    cfg.transfer_characteristics = 1;
    cfg.matrix_coefficients = 1;
    cfg.color_range = 0;
    cfg.enc_mode = (int8_t)plan[PRESET];
    cfg.level_of_parallelism = plan[LEVEL];
    cfg.rate_control_mode = SVT_AV1_RC_MODE_CBR;
    cfg.target_bit_rate = plan[KBPS] * 1000;
    cfg.pred_structure = 1; // low delay
    cfg.intra_refresh_type = SVT_AV1_KF_REFRESH;
    cfg.intra_period_length = (int32_t)plan[KEYINT] - 1;
    cfg.enable_overlays = false;
    cfg.enable_tf = 0;
    cfg.look_ahead_distance = 0;
#ifdef SVT_TEST_VQ
    // A successful parse alone does not prove that low delay honoured the
    // settings. The lab caller checks both probe and live configuration logs.
    require(svt_av1_enc_parse_parameter(&cfg, "tune", "0") == EB_ErrorNone);
    require(svt_av1_enc_parse_parameter(&cfg, "enable-variance-boost", "1") == EB_ErrorNone);
#endif
    require(svt_av1_enc_set_parameter(encoder, &cfg) == EB_ErrorNone);
    require(svt_av1_enc_init(encoder) == EB_ErrorNone);
}

static void submit(uint8_t *base, uint32_t i) {
    uint32_t w = plan[WIDTH], y = w * plan[HEIGHT], stride = y + y / 2;
    EbSvtIOFormat image = {
        .luma = base, .cb = base + y, .cr = base + y + y / 4,
        .y_stride = w, .cb_stride = w / 2, .cr_stride = w / 2
    };
    EbBufferHeaderType input = {
        .size = sizeof input, .p_buffer = (uint8_t *)&image,
        .n_filled_len = stride, .n_alloc_len = stride,
        .pts = i, .pic_type = EB_AV1_INVALID_PICTURE
    };
    // The pinned API imports the picture during this call. A backend
    // retaining the source pointers would need a separate release hook.
    require(svt_av1_enc_send_picture(encoder, &input) == EB_ErrorNone);
}

static void end_input(void) {
    EbBufferHeaderType eos = { .size = sizeof eos, .flags = EB_BUFFERFLAG_EOS };
    require(svt_av1_enc_send_picture(encoder, &eos) == EB_ErrorNone);
}

static void close_stream(void) {
    require(svt_av1_enc_deinit(encoder) == EB_ErrorNone);
    require(svt_av1_enc_deinit_handle(encoder) == EB_ErrorNone);
    encoder = NULL;
}

static EbBufferHeaderType *receive_packet(int done, int *eos) {
    EbBufferHeaderType *out = NULL;
    require(svt_av1_enc_get_packet(encoder, &out, done) == EB_ErrorNone && out);
    require(!(out->flags & (EB_BUFFERFLAG_ERROR_MASK | EB_BUFFERFLAG_SHOW_EXT | EB_BUFFERFLAG_IS_ALT_REF)));
    *eos = (out->flags & EB_BUFFERFLAG_EOS) != 0;
    require(out->n_filled_len ? out->p_buffer != NULL : *eos);
    return out;
}

// SVT 4.0.0's pre-input stream_header can differ from the actual sequence
// OBU. Probe one flat picture with identical settings in a separate instance.
// The new slots are zero-filled and the host waits for the open receipt.
// The host extracts av1C and still requires all real sequence OBUs to match.
static void probe_and_open(uint8_t *slots) {
    uint8_t sample[4096];
    uint32_t length = 0;
    open_stream();
    submit(slots, 0);
    end_input();
    int eos = 0;
    while (!eos) {
        EbBufferHeaderType *out = receive_packet(1, &eos);
        if (out->n_filled_len) {
            require(!length && !out->pts && out->n_filled_len <= sizeof sample);
            length = out->n_filled_len;
            memcpy(sample, out->p_buffer, length);
        }
        svt_av1_enc_release_out_buffer(&out);
    }
    require(length);
    close_stream();
    open_stream();
    uint32_t receipt[WORDS + 1];
    memcpy(receipt, plan, sizeof plan);
    receipt[WORDS] = length;
    reply(receipt, WORDS + 1, sample, length);
}

// The low-delay receive API may block. Keep input moving while it does.
// Serialize each complete reply, including its payload. An output that races
// ahead of send_picture returning must wait for the corresponding release.
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t released = PTHREAD_COND_INITIALIZER;
static uint32_t consumed;

static void *drain(void *unused) {
    (void)unused;
    uint32_t count = 0;
    int eos = 0;
    while (!eos) {
        EbBufferHeaderType *out = receive_packet(count == plan[FRAMES], &eos);
        if (out->n_filled_len) {
            require(count < plan[FRAMES] && out->pts == (int64_t)count);
            require(out->n_filled_len <= (16u << 20));
            require(!pthread_mutex_lock(&lock));
            while (consumed <= count) require(!pthread_cond_wait(&released, &lock));
            reply((uint32_t[]){ PACKET, count, out->n_filled_len }, 3, out->p_buffer, out->n_filled_len);
            ++count;
            require(!pthread_mutex_unlock(&lock));
        }
        svt_av1_enc_release_out_buffer(&out);
    }
    require(count == plan[FRAMES]);
    return NULL;
}

int main(void) {
    // The duplex socket arrives on fd 1. Keep library diagnostics off it.
    wire = dup(STDOUT_FILENO);
    require(wire >= 0 && dup2(STDERR_FILENO, STDOUT_FILENO) == STDOUT_FILENO);
    for (unsigned i = 0; i < WORDS; ++i) plan[i] = receive_word();
    uint32_t w = plan[WIDTH], h = plan[HEIGHT], p = plan[PRESET];
#ifdef SVT_TEST_VQ
    // Separate SVQ1 lab handshake. An ordinary SVT1 host must decline.
    require(plan[MAGIC] == 0x31515653u && (p == 8 || p == 10) && plan[LEVEL] == 1);
    cpu_set_t available, selected;
    require(!sched_getaffinity(0, sizeof available, &available));
    int budget = CPU_COUNT(&available) - 1;
    require(budget > 0);
    if (budget > 2) budget = 2;
    CPU_ZERO(&selected);
    for (int i = 0; i < CPU_SETSIZE && budget; ++i) {
        if (CPU_ISSET(i, &available)) {
            CPU_SET(i, &selected);
            --budget;
        }
    }
    require(!budget && !sched_setaffinity(0, sizeof selected, &selected));
#else
    require(plan[MAGIC] == 0x31545653u);
    require(p == 4 || p == 6 || p == 8 || p == 10);
#endif
    require(w >= 64 && w <= 4096 && h >= 64 && h <= 2160 && !((w | h) & 1));
    require(plan[DEN] && plan[DEN] <= 1001 && plan[NUM] >= plan[DEN] && plan[NUM] <= 120 * plan[DEN]);
    require(plan[FRAMES] && plan[FRAMES] <= 10000000 && plan[KEYINT] && plan[KEYINT] <= 100000);
    require(plan[KBPS] >= 50 && plan[KBPS] <= 100000 && (plan[LEVEL] == 1 || plan[LEVEL] == 2));
    uint32_t y = w * h, stride = y + y / 2;
#ifdef SVT_TEST_KEEP_SLOTS
    // No-reuse oracle only. Keep every input intact through deinit.
    require(plan[FRAMES] <= 18);
    const uint32_t slot_count = plan[FRAMES];
#else
    const uint32_t slot_count = 2;
#endif
    struct stat st;
    require(!fstat(STDIN_FILENO, &st) && S_ISREG(st.st_mode) && st.st_size == slot_count * stride);
    uint8_t *slots = mmap(NULL, slot_count * stride, PROT_READ, MAP_SHARED, STDIN_FILENO, 0);
    require(slots != MAP_FAILED);
    probe_and_open(slots);
    pthread_t reader;
    require(!pthread_create(&reader, NULL, drain, NULL));
    for (uint32_t i = 0; i < plan[FRAMES]; ++i) {
        require(receive_word() == i);
        uint8_t *base = slots + (i % slot_count) * stride;
        submit(base, i);
        require(!pthread_mutex_lock(&lock));
        reply((uint32_t[]){ CONSUMED, consumed }, 2, NULL, 0);
        ++consumed;
        require(!pthread_cond_signal(&released));
        require(!pthread_mutex_unlock(&lock));
    }
    end_input();
    require(!pthread_join(reader, NULL));
    close_stream();
    require(!munmap(slots, slot_count * stride));
    reply((uint32_t[]){ END, consumed }, 2, NULL, 0);
    return 0;
}
