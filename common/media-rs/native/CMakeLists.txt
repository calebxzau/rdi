cmake_minimum_required(VERSION 3.16)
project(rdi_media C)
if(MSVC)
    set(CMAKE_MSVC_RUNTIME_LIBRARY MultiThreaded)
    set(OPUS_STATIC_RUNTIME ON CACHE BOOL "" FORCE)
endif()
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(BUILD_TESTING OFF CACHE BOOL "" FORCE)
set(OPUS_BUILD_TESTING OFF CACHE BOOL "" FORCE)
set(OPUS_BUILD_PROGRAMS OFF CACHE BOOL "" FORCE)
set(CMAKE_POLICY_VERSION_MINIMUM 3.5)
add_subdirectory("${ogg_SRC}" ogg EXCLUDE_FROM_ALL)
add_subdirectory("${opus_SRC}" opus EXCLUDE_FROM_ALL)

# The local reader from opusfile 0.12's Makefile.am. No opusurl or OpenSSL.
add_library(opusfile STATIC
    "${opusfile_SRC}/src/info.c" "${opusfile_SRC}/src/internal.c"
    "${CMAKE_BINARY_DIR}/opusfile.c" "${opusfile_SRC}/src/stream.c")
target_include_directories(opusfile PRIVATE "${opusfile_SRC}/include" "${opusfile_SRC}/src")
target_link_libraries(opusfile PRIVATE opus ogg)
foreach(lib ogg opus opusfile)
    set_target_properties(${lib} PROPERTIES ARCHIVE_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/lib"
        OUTPUT_NAME "${lib}" DEBUG_POSTFIX "")
endforeach()

# Point libavif at this build's dav1d, including on hosts with a system copy.
set(DAV1D_LIBRARY "${dav1d_SRC}/lib/${CMAKE_STATIC_LIBRARY_PREFIX}dav1d${CMAKE_STATIC_LIBRARY_SUFFIX}" CACHE FILEPATH "" FORCE)
set(DAV1D_INCLUDE_DIR "${dav1d_SRC}/include" CACHE PATH "" FORCE)
include(aom.cmake)
set(AVIF_CODEC_DAV1D SYSTEM)
set(AVIF_LIBYUV OFF)
set(AVIF_LIBSHARPYUV OFF)
set(AVIF_LIBXML2 OFF)
add_subdirectory("${avif_SRC}" avif EXCLUDE_FROM_ALL)
set_target_properties(avif PROPERTIES ARCHIVE_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/lib")
# A root-level target also works with Visual Studio's nested solution.
if(NOT TARGET Ogg::ogg)
    add_library(Ogg::ogg ALIAS ogg)
endif()
foreach(option BUILD_CXXLIBS BUILD_PROGRAMS BUILD_EXAMPLES BUILD_DOCS INSTALL_MANPAGES
               INSTALL_PKGCONFIG_MODULES INSTALL_CMAKE_CONFIG_MODULE ENABLE_MULTITHREADING)
    set(${option} OFF CACHE BOOL "" FORCE)
endforeach()
add_subdirectory("${flac_SRC}" flac EXCLUDE_FROM_ALL)

add_library(vorbis STATIC)
foreach(unit mdct smallft block envelope window lsp lpc analysis synthesis psy info floor1
             floor0 res0 mapping0 registry codebook sharedbook lookup bitrate vorbisfile)
    target_sources(vorbis PRIVATE "${vorbis_SRC}/lib/${unit}.c")
endforeach()
target_include_directories(vorbis PRIVATE "${vorbis_SRC}/lib" PUBLIC "${vorbis_SRC}/include")
target_link_libraries(vorbis PUBLIC ogg)

add_library(opusenc STATIC)
foreach(unit ogg_packer opus_header opusenc picture resample unicode_support)
    target_sources(opusenc PRIVATE "${opusenc_SRC}/src/${unit}.c")
endforeach()
target_include_directories(opusenc PUBLIC "${opusenc_SRC}/include" "${opusenc_SRC}/src")
target_compile_definitions(opusenc PUBLIC RANDOM_PREFIX=libopusenc OUTSIDE_SPEEX
    PRIVATE PACKAGE_NAME="libopusenc" PACKAGE_VERSION="0.3")
target_link_libraries(opusenc PUBLIC opus)

add_library(encode STATIC encode.c)
target_compile_definitions(encode PRIVATE FLAC__NO_DLL)
target_link_libraries(encode PRIVATE vorbis FLAC opusenc avif)
foreach(lib FLAC opusenc vorbis encode)
    set_target_properties(${lib} PROPERTIES ARCHIVE_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/lib"
        OUTPUT_NAME "${lib}" DEBUG_POSTFIX "")
endforeach()
add_custom_target(rdi_codecs DEPENDS opusfile encode)
