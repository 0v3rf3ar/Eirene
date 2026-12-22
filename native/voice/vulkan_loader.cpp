// ggml uses Vulkan-Hpp dynamic dispatch. Resolve its remaining entry
// points on demand so a machine without a Vulkan runtime can still run Eirene.
#include "ggml-vulkan.h"
#include <cstdlib>
#include <vulkan/vulkan.h>
#ifdef _WIN32
#include <windows.h>
static auto symbol(const char *name) {
    static auto lib = LoadLibraryExW(L"vulkan-1.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    return lib ? GetProcAddress(lib, name) : nullptr;
}
#else
#include <dlfcn.h>
static auto symbol(const char *name) {
    static auto lib = dlopen("libvulkan.so.1", RTLD_NOW | RTLD_LOCAL);
    return lib ? dlsym(lib, name) : nullptr;
}
#endif

void register_voice_vulkan() {
    static const bool registered = [] {
        if (std::getenv("GGML_DISABLE_VULKAN") || !symbol("vkGetDeviceProcAddr") ||
            !symbol("vkCmdCopyBuffer") || !symbol("vkGetPhysicalDeviceFeatures2"))
            return false;
        auto get = reinterpret_cast<PFN_vkGetInstanceProcAddr>(symbol("vkGetInstanceProcAddr"));
        if (!get)
            return false;
        auto version = reinterpret_cast<PFN_vkEnumerateInstanceVersion>(
            get(nullptr, "vkEnumerateInstanceVersion"));
        uint32_t api = 0;
        if (!version || version(&api) != VK_SUCCESS || api < VK_API_VERSION_1_2)
            return false;
        auto reg = ggml_backend_vk_reg();
        if (!reg)
            return false;
        ggml_backend_register(reg);
        return true;
    }();
    (void)registered;
}

extern "C" VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance instance,
                                                                          const char *name) {
    static auto get = reinterpret_cast<PFN_vkGetInstanceProcAddr>(symbol("vkGetInstanceProcAddr"));
    return get(instance, name);
}

extern "C" VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice device,
                                                                        const char *name) {
    static auto get = reinterpret_cast<PFN_vkGetDeviceProcAddr>(symbol("vkGetDeviceProcAddr"));
    return get ? get(device, name) : nullptr;
}

extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdCopyBuffer(VkCommandBuffer cmd, VkBuffer src,
                                                      VkBuffer dst, uint32_t count,
                                                      const VkBufferCopy *regions) {
    static auto copy = reinterpret_cast<PFN_vkCmdCopyBuffer>(symbol("vkCmdCopyBuffer"));
    copy(cmd, src, dst, count, regions);
}

extern "C" VKAPI_ATTR void VKAPI_CALL
vkGetPhysicalDeviceFeatures2(VkPhysicalDevice device, VkPhysicalDeviceFeatures2 *features) {
    static auto query =
        reinterpret_cast<PFN_vkGetPhysicalDeviceFeatures2>(symbol("vkGetPhysicalDeviceFeatures2"));
    query(device, features);
}
