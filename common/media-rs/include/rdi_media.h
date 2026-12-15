#pragma once
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif

#define RDI_MEDIA_ABI 2
typedef struct RdiOpus RdiOpus;
int32_t rdi_media_abi(void);

// RGBA8, straight alpha, width * height * 4 tightly packed bytes.
typedef struct RdiImage {
    uint32_t width, height;
    uint8_t *pixels;
} RdiImage;

// texture=1 enables old RDI pack compatibility. Use 0 for ordinary images.
// Input must remain readable for the call and must not overlap out.
// Returns 0 on success, otherwise a negative error and an empty output.
// -1 invalid argument, -2 size limit, -3 allocation, -4 panic, -(100+avifResult) codec.
int32_t rdi_avif_decode(const uint8_t *input, size_t size, uint32_t max_dimension,
                        uint32_t texture, RdiImage *out);
// Return the unmodified result before reusing out. Clears the struct.
void rdi_image_free(RdiImage *out);

// Upload. Input and output must be disjoint. Release a successful output once.
// 0 success, 1 longer than 10 seconds, 2 unreadable audio, 3 encoder failure.
// Negative errors indicate invalid arguments or dimensions as for decode.
typedef struct RdiBuffer { uint8_t *data; size_t len; } RdiBuffer;
// Straight RGBA8, high=0 for 420 or 1 for 444, threads=1..4.
int32_t rdi_avif_encode(const uint8_t *rgba, size_t size, uint32_t width, uint32_t height,
                        uint32_t high, uint32_t threads, RdiBuffer *out);
int32_t rdi_ogg_transcode(const uint8_t *ogg, size_t size, RdiBuffer *out);
void rdi_buffer_free(RdiBuffer *out);

// All operations are synchronous. Serialize each handle, including close.
// The caller owns ctx until close. The callback must not reenter this handle.
// Fill up to capacity bytes. Return bytes read, 0 for EOF, negative on failure.
typedef int32_t (*RdiRead)(void *ctx, uint8_t *dst, int32_t capacity);
// Returns output channels (1 or 2), or a negative error and a null handle.
int32_t rdi_opus_open(void *ctx, RdiRead read, RdiOpus **out);
// Exclusive output buffer, at least one frame. Returns bytes written at
// 48 kHz PCM16LE, 0 for EOF, negative on failure. Close after failure.
int32_t rdi_opus_read(RdiOpus *stream, uint8_t *dst, int32_t capacity);
// Consume a successful open exactly once. NULL is allowed.
void rdi_opus_close(RdiOpus *stream);

#ifdef __cplusplus
}
#endif
