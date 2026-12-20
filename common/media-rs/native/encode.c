// Private adapters for the codec structs, callback tables and varargs APIs.
// No pointers retained after return. Output is copied into Rust-owned storage.
#include <avif/avif.h>
#include <vorbis/vorbisfile.h>
#include <FLAC/stream_decoder.h>
#include <opusenc.h>
#include "speex_resampler.h"
#include <stdlib.h>
#include <string.h>
#include <math.h>

typedef int (*Sink)(void *, const uint8_t *, size_t);
enum { OK, TOO_LONG, BAD_INPUT, ENCODER_FAILED };

int encode_image(const uint8_t *rgba, unsigned width, unsigned height, unsigned high,
                 unsigned threads, Sink sink, void *ctx) {
    avifImage *image = avifImageCreate(width, height, 10, high ? AVIF_PIXEL_FORMAT_YUV444 : AVIF_PIXEL_FORMAT_YUV420);
    avifEncoder *enc = avifEncoderCreate();
    avifRWData data = AVIF_DATA_EMPTY;
    int status = ENCODER_FAILED;
    if (!image || !enc) goto done;
    image->colorPrimaries = AVIF_COLOR_PRIMARIES_BT709;
    image->transferCharacteristics = AVIF_TRANSFER_CHARACTERISTICS_SRGB;
    image->matrixCoefficients = AVIF_MATRIX_COEFFICIENTS_BT709;
    image->yuvRange = AVIF_RANGE_FULL;
    avifRGBImage rgb;
    avifRGBImageSetDefaults(&rgb, image);
    rgb.depth = 8;
    rgb.format = AVIF_RGB_FORMAT_RGBA;
    rgb.pixels = (uint8_t *)rgba;
    rgb.rowBytes = width * 4;
    if (avifImageRGBToYUV(image, &rgb) != AVIF_RESULT_OK) goto done;
    enc->codecChoice = AVIF_CODEC_CHOICE_AOM;
    enc->speed = 6;
    enc->maxThreads = (int)threads;
    enc->quality = 52; // libavif maps 52/100 to quantizer 30/63.
    enc->qualityAlpha = AVIF_QUALITY_LOSSLESS;
    if (avifEncoderWrite(enc, image, &data) == AVIF_RESULT_OK)
        status = sink(ctx, data.data, data.size);
done:
    avifRWDataFree(&data);
    if (enc) avifEncoderDestroy(enc);
    if (image) avifImageDestroy(image);
    return status;
}

typedef struct {
    const uint8_t *data;
    size_t left;
    unsigned rate, frames;
    float *pcm;
    int status;
} Audio;

static size_t read_bytes(void *buf, size_t size, size_t count, void *ctx) {
    Audio *a = ctx;
    if (!size) return 0;
    if (count > a->left / size) count = a->left / size;
    memcpy(buf, a->data, size * count);
    a->data += size * count;
    a->left -= size * count;
    return count;
}

// Cap the actual decoded frames, even if the container lies about duration.
static int reserve(Audio *a, unsigned rate, unsigned channels, unsigned count) {
    if (channels < 1 || channels > 8 || rate < 8000 || rate > 192000 ||
        (a->rate && a->rate != rate)) return BAD_INPUT;
    if (count > 10 * rate - a->frames) return TOO_LONG;
    if (!a->pcm) {
        a->rate = rate;
        a->pcm = malloc(10 * rate * 2 * sizeof(float));
        if (!a->pcm) return ENCODER_FAILED;
    }
    return OK;
}

// Input in Vorbis order. Omit LFE and normalize the same way as the Opus reader.
static void mix(Audio *a, const float *s, unsigned n) {
    const float k = 0.70710678f;
    float l = s[0], r = s[1], scale = 1;
    if (n == 1) l = r = k * l;
    if (n == 4) {
        l += k * s[2]; r += k * s[3]; scale += k;
    } else if (n >= 3) {
        l += k * s[1]; r = s[2] + k * s[1]; scale += k;
        if (n >= 5) { l += k * s[3]; r += k * s[4]; scale += k; }
        if (n == 7) { l += 0.5f * s[5]; r += 0.5f * s[5]; scale += 0.5f; }
        if (n == 8) { l += k * s[5]; r += k * s[6]; scale += k; }
    }
    a->pcm[2 * a->frames] = l / scale;
    a->pcm[2 * a->frames + 1] = r / scale;
    a->frames++;
}

static int vorbis(Audio *a) {
    OggVorbis_File file;
    ov_callbacks callbacks = {read_bytes, NULL, NULL, NULL};
    if (ov_open_callbacks(a, &file, NULL, 0, callbacks)) return BAD_INPUT;
    int status = OK;
    for (;;) {
        float **pcm;
        long count = ov_read_float(&file, &pcm, 4096, NULL);
        if (!count) break;
        vorbis_info *info = ov_info(&file, -1);
        if (!info || count < 0) { status = BAD_INPUT; break; }
        status = reserve(a, info->rate, info->channels, count);
        if (status) break;
        for (long i = 0; i < count; ++i) {
            float s[8] = {0};
            for (int c = 0; c < info->channels; ++c) s[c] = pcm[c][i];
            mix(a, s, info->channels);
        }
    }
    ov_clear(&file);
    return status;
}

static FLAC__StreamDecoderReadStatus flac_read(const FLAC__StreamDecoder *d,
        FLAC__byte buf[], size_t *len, void *ctx) {
    *len = read_bytes(buf, 1, *len, ctx);
    return *len ? FLAC__STREAM_DECODER_READ_STATUS_CONTINUE : FLAC__STREAM_DECODER_READ_STATUS_END_OF_STREAM;
}
static void flac_error(const FLAC__StreamDecoder *d, FLAC__StreamDecoderErrorStatus error, void *ctx) {
    Audio *a = ctx;
    if (!a->status) a->status = BAD_INPUT;
}
static FLAC__StreamDecoderWriteStatus flac_write(const FLAC__StreamDecoder *d, const FLAC__Frame *frame,
        const FLAC__int32 *const buf[], void *ctx) {
    Audio *a = ctx;
    const FLAC__FrameHeader *h = &frame->header;
    if (!a->status) a->status = reserve(a, h->sample_rate, h->channels, h->blocksize);
    if (a->status) return FLAC__STREAM_DECODER_WRITE_STATUS_ABORT;
    const float gain = ldexpf(1, 1 - (int)h->bits_per_sample);
    static const unsigned order[9][8] = {{0}, {0}, {0,1}, {0,2,1}, {0,1,2,3}, {0,2,1,3,4},
        {0,2,1,4,5,3}, {0,2,1,5,6,4,3}, {0,2,1,6,7,4,5,3}};
    for (unsigned i = 0; i < h->blocksize; ++i) {
        float s[8] = {0};
        for (unsigned c = 0; c < h->channels; ++c) s[c] = buf[order[h->channels][c]][i] * gain;
        mix(a, s, h->channels);
    }
    return FLAC__STREAM_DECODER_WRITE_STATUS_CONTINUE;
}

static int flac(Audio *a) {
    FLAC__StreamDecoder *d = FLAC__stream_decoder_new();
    if (!d) return ENCODER_FAILED;
    FLAC__bool ok = FLAC__stream_decoder_init_ogg_stream(d, flac_read, NULL, NULL, NULL, NULL,
        flac_write, NULL, flac_error, a) == FLAC__STREAM_DECODER_INIT_STATUS_OK &&
        FLAC__stream_decoder_process_until_end_of_stream(d);
    FLAC__stream_decoder_delete(d);
    return a->status ? a->status : (ok ? OK : BAD_INPUT);
}

int encode_sound(const float *pcm, unsigned frames, unsigned rate, int32_t serial, Sink sink, void *ctx) {
    if (!frames) return BAD_INPUT;
    int status = ENCODER_FAILED, err;
    unsigned wanted = (unsigned)(((uint64_t)frames * 24000 + rate - 1) / rate);
    float *out = malloc(wanted * 2 * sizeof(float));
    SpeexResamplerState *resampler = speex_resampler_init(2, rate, 24000, 5, &err);
    OggOpusComments *comments = ope_comments_create();
    OggOpusEnc *enc = NULL;
    if (!out || !resampler || !comments) goto done;
    speex_resampler_skip_zeros(resampler);
    unsigned produced = wanted;
    if (speex_resampler_process_interleaved_float(resampler, pcm, &frames, out, &produced)) goto done;
    if (produced < wanted) {
        unsigned pad = speex_resampler_get_input_latency(resampler) + 32;
        float *zeros = calloc(pad * 2, sizeof(float));
        if (!zeros) goto done;
        unsigned tail = wanted - produced;
        err = speex_resampler_process_interleaved_float(resampler, zeros, &pad, out + produced * 2, &tail);
        free(zeros);
        if (err || produced + tail != wanted) goto done;
    }
    enc = ope_encoder_create_pull(comments, 24000, 2, 0, &err);
    // Set the stream serial before libopusenc writes headers or generates a random one.
    if (!enc || ope_encoder_ctl(enc, OPE_SET_SERIALNO(serial)) ||
        ope_encoder_ctl(enc, OPUS_SET_BITRATE(48000)) ||
        ope_encoder_ctl(enc, OPE_SET_COMMENT_PADDING(0)) ||
        ope_encoder_write_float(enc, out, wanted) || ope_encoder_drain(enc)) goto done;
    unsigned char *page;
    opus_int32 length;
    while ((err = ope_encoder_get_page(enc, &page, &length, 1)) > 0) {
        if (length <= 0 || sink(ctx, page, length)) goto done;
    }
    if (!err) status = OK;
done:
    if (enc) ope_encoder_destroy(enc);
    if (comments) ope_comments_destroy(comments);
    if (resampler) speex_resampler_destroy(resampler);
    free(out);
    return status;
}

int convert_sound(const uint8_t *data, size_t len, int is_flac, int32_t serial, Sink sink, void *ctx) {
    Audio a = {data, len};
    int status = is_flac ? flac(&a) : vorbis(&a);
    if (!status) status = encode_sound(a.pcm, a.frames, a.rate, serial, sink, ctx);
    free(a.pcm);
    return status;
}
