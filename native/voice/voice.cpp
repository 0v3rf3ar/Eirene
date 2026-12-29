#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <algorithm>
#include <atomic>
#include <cstring>
#include <iterator>
#include <limits>
#include <new>

#define MA_NO_NULL
#define MA_NO_ENGINE
#define MA_NO_NODE_GRAPH
#define MA_NO_RESOURCE_MANAGER
#define MA_NO_DECODING
#define MA_NO_ENCODING
#define MA_NO_GENERATION
#define MINIAUDIO_IMPLEMENTATION
#include "miniaudio.h"

// The callback only appends. Publishing the length makes the immutable prefix
// visible to the UI without allocating or taking locks on the audio thread.
struct Capture {
    ma_device device;
    std::atomic<size_t> count{0};
    float samples[16000 * 120];
};

static void record(ma_device *device, void *, const void *input, ma_uint32 frames) {
    auto *mic = static_cast<Capture *>(device->pUserData);
    size_t pos = mic->count.load(std::memory_order_relaxed);
    size_t n = std::min<size_t>(frames, std::size(mic->samples) - pos);
    if (input && n) {
        std::memcpy(mic->samples + pos, input, n * sizeof(float));
        mic->count.store(pos + n, std::memory_order_release);
    }
}

extern "C" {
Capture *voice_open() {
    auto *mic = new (std::nothrow) Capture;
    if (!mic)
        return nullptr;
    auto config = ma_device_config_init(ma_device_type_capture);
    config.capture.format = ma_format_f32;
    config.capture.channels = 1;
    config.sampleRate = 16000;
    config.dataCallback = record;
    config.pUserData = mic;
    if (ma_device_init(nullptr, &config, &mic->device) == MA_SUCCESS)
        return mic;
    delete mic;
    return nullptr;
}

bool voice_begin(Capture *mic) {
    // The previous stop has joined the callback. Publish a fresh prefix.
    mic->count.store(0, std::memory_order_relaxed);
    return ma_device_start(&mic->device) == MA_SUCCESS;
}

void voice_pause(Capture *mic) {
    ma_device_stop(&mic->device);
}

size_t voice_samples(Capture *mic, const float **samples) {
    *samples = mic->samples;
    return mic->count.load(std::memory_order_acquire);
}

void voice_stop(Capture *mic) {
    ma_device_uninit(&mic->device);
    delete mic;
}

}
