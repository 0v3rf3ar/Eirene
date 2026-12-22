#ifndef NOMINMAX
#define NOMINMAX
#endif
#include "whisper.h"
#include "ggml-backend.h"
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

#ifdef GGML_USE_VULKAN
void register_voice_vulkan();
#endif

extern "C" {
Capture *voice_start() {
    auto *mic = new (std::nothrow) Capture;
    if (!mic)
        return nullptr;
    auto config = ma_device_config_init(ma_device_type_capture);
    config.capture.format = ma_format_f32;
    config.capture.channels = 1;
    config.sampleRate = 16000;
    config.dataCallback = record;
    config.pUserData = mic;
    if (ma_device_init(nullptr, &config, &mic->device) == MA_SUCCESS) {
        if (ma_device_start(&mic->device) == MA_SUCCESS)
            return mic;
        ma_device_uninit(&mic->device);
    }
    delete mic;
    return nullptr;
}

size_t voice_samples(Capture *mic, const float **samples) {
    *samples = mic->samples;
    return mic->count.load(std::memory_order_acquire);
}

void voice_stop(Capture *mic) {
    ma_device_uninit(&mic->device);
    delete mic;
}

whisper_context *voice_load(void *bytes, size_t length, bool *gpu) try {
    auto quiet = [](ggml_log_level, const char *, void *) {};
    whisper_log_set(quiet, nullptr);
    ggml_log_set(quiet, nullptr);
    auto params = whisper_context_default_params();
    params.use_gpu = false;
    // Whisper numbers GPUs separately from CPU and other backend devices.
    if (*gpu) {
#ifdef GGML_USE_VULKAN
        register_voice_vulkan();
#endif
        int index = 0;
        for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
            auto dev = ggml_backend_dev_get(i);
            auto type = ggml_backend_dev_type(dev);
            if (type != GGML_BACKEND_DEVICE_TYPE_GPU && type != GGML_BACKEND_DEVICE_TYPE_IGPU)
                continue;
            if (!params.use_gpu || type == GGML_BACKEND_DEVICE_TYPE_GPU) {
                params.use_gpu = true;
                params.gpu_device = index;
            }
            if (type == GGML_BACKEND_DEVICE_TYPE_GPU)
                break;
            ++index;
        }
    }
    *gpu = params.use_gpu;
    return whisper_init_from_buffer_with_params(bytes, length, params);
} catch (...) {
    return nullptr;
}

// After six identical cycles, block just the next token in the loop.
// The decoder can still finish or continue with different speech.
static void suppress_loop(whisper_context *, whisper_state *, const whisper_token_data *tokens,
                          int count, float *logits, void *) {
    for (int width = 1; width <= 8 && 6 * width <= count; ++width) {
        int i = count - 6 * width;
        while (i < count - width && tokens[i].id == tokens[i + width].id)
            ++i;
        if (i == count - width) {
            logits[tokens[i].id] = -std::numeric_limits<float>::infinity();
            break;
        }
    }
}

int voice_decode(whisper_context *ctx, const float *samples, int count, int threads, bool retry,
                 bool (*abort)(void *), void *cancel) {
    auto params = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    params.abort_callback = abort;
    params.abort_callback_user_data = cancel;
    params.logits_filter_callback = suppress_loop;
    params.language = "en";
    params.n_threads = threads;
    params.no_context = true;
    params.suppress_nst = true; // Suppress non-speech captions in previews and final text.
    params.no_timestamps = true;
    params.print_progress = params.print_realtime = params.print_timestamps = false;
    // Only a suspect final transcript gets a second pass. Whisper
    // uses 50 encoder positions per second. Keep about 2.5 s of padding.
    params.audio_ctx = std::min(1500, 128 + count / 320);
    params.temperature = retry ? 0.3f : 0.0f;
    params.greedy.best_of = retry ? 2 : 1;
    params.temperature_inc = 0;
    try {
        if (whisper_full(ctx, params, samples, count) != 0)
            return -1;
        return whisper_full_n_segments(ctx);
    } catch (...) {
        return -1;
    }
}
}
