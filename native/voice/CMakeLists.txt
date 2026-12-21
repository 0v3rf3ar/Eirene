cmake_minimum_required(VERSION 3.18)
project(eirene_voice LANGUAGES C CXX)
set(CMAKE_ARCHIVE_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/lib")
set(CMAKE_ARCHIVE_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/lib")
foreach(flag BUILD_SHARED_LIBS GGML_NATIVE GGML_OPENMP GGML_BLAS GGML_ACCELERATE
             GGML_METAL GGML_CCACHE WHISPER_BUILD_TESTS WHISPER_BUILD_EXAMPLES
             WHISPER_BUILD_SERVER GGML_AVX GGML_AVX2 GGML_SSE42 GGML_BMI2 GGML_F16C GGML_FMA)
    set(${flag} OFF CACHE BOOL "" FORCE)
endforeach()
add_subdirectory("${SOURCE_DIR}/whisper.cpp-1.9.5" whisper-build EXCLUDE_FROM_ALL)
add_library(eirene_voice STATIC voice.cpp)
target_link_libraries(eirene_voice PRIVATE whisper)
target_include_directories(eirene_voice PRIVATE "${SOURCE_DIR}")
target_compile_features(eirene_voice PRIVATE cxx_std_17)
