// CI only, never shipped: a JVM agent for macOS VMs without a GPU (GitHub runners, and NoMac
// before). Their only OpenGL is the Apple Software Renderer, but GLFW's nsgl_context.m always asks
// for NSOpenGLPFAAccelerated, finds no pixel format and Minecraft cannot open its window. This
// drops that one attribute from -[NSOpenGLPixelFormat initWithAttributes:]. Real Macs have a
// hardware renderer, so the CI game test does not prove the window opens on a player's GPU.
//
// Loaded through JDK_JAVA_OPTIONS=-agentpath:<dylib>, which every JVM of the test sees. Only the
// game client starts with -XstartOnFirstThread (GLFW needs the main thread), so only it loads
// AppKit and gets the patch; the server and the launcher's Java probes are left alone.
//
// clang -dynamiclib -O2 -o swgl.dylib swgl.c -lobjc
#include <dlfcn.h>
#include <crt_externs.h>
#include <objc/runtime.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

// NSOpenGLPixelFormatAttribute values (AppKit's NSOpenGL.h).
enum {
    ACCELERATED = 73,
    AUX_BUFFERS = 7,
    COLOR_SIZE = 8,
    ALPHA_SIZE = 11,
    DEPTH_SIZE = 12,
    STENCIL_SIZE = 13,
    ACCUM_SIZE = 14,
    SAMPLE_BUFFERS = 55,
    SAMPLES = 56,
    RENDERER_ID = 70,
    SCREEN_MASK = 84,
    OPENGL_PROFILE = 99,
    VIRTUAL_SCREEN_COUNT = 128,
};
enum { MAX_ATTRIBUTES = 128 };

typedef id (*InitWithAttributes)(id, SEL, const uint32_t *);
static InitWithAttributes original;

static int takes_value(uint32_t attribute) {
    switch (attribute) {
    case AUX_BUFFERS: case COLOR_SIZE: case ALPHA_SIZE: case DEPTH_SIZE: case STENCIL_SIZE:
    case ACCUM_SIZE: case SAMPLE_BUFFERS: case SAMPLES: case RENDERER_ID: case SCREEN_MASK:
    case OPENGL_PROFILE: case VIRTUAL_SCREEN_COUNT:
        return 1;
    default:
        return 0;
    }
}

static id without_accelerated(id self, SEL selector, const uint32_t *attributes) {
    uint32_t copy[MAX_ATTRIBUTES];
    size_t n = 0;
    size_t i = 0;
    // Zero ends the list only where an attribute is expected; a value may be zero.
    while (attributes != NULL && attributes[i] != 0 && n + 3 < MAX_ATTRIBUTES) {
        uint32_t attribute = attributes[i++];
        int value = takes_value(attribute);
        if (attribute == ACCELERATED) {
            continue;
        }
        copy[n++] = attribute;
        if (value) {
            copy[n++] = attributes[i++];
        }
    }
    copy[n] = 0;
    return original(self, selector, attributes == NULL ? NULL : copy);
}

static int client_jvm(void) {
    char **argv = *_NSGetArgv();
    for (int i = 0; i < *_NSGetArgc(); i++) {
        if (strcmp(argv[i], "-XstartOnFirstThread") == 0) {
            return 1;
        }
    }
    return 0;
}

__attribute__((visibility("default"))) int Agent_OnLoad(void *vm, char *options, void *reserved) {
    (void)vm;
    (void)options;
    (void)reserved;
    if (!client_jvm()) {
        return 0;
    }
    if (dlopen("/System/Library/Frameworks/AppKit.framework/AppKit", RTLD_LAZY | RTLD_GLOBAL) == NULL) {
        fprintf(stderr, "swgl: AppKit did not load: %s\n", dlerror());
        return 0;
    }
    Class pixel_format = objc_getClass("NSOpenGLPixelFormat");
    Method method = pixel_format == Nil ? NULL : class_getInstanceMethod(pixel_format, sel_registerName("initWithAttributes:"));
    if (method == NULL) {
        fprintf(stderr, "swgl: -[NSOpenGLPixelFormat initWithAttributes:] not found\n");
        return 0;
    }
    original = (InitWithAttributes)method_setImplementation(method, (IMP)without_accelerated);
    fprintf(stderr, "swgl: NSOpenGLPFAAccelerated is dropped from pixel format requests\n");
    return 0;
}
