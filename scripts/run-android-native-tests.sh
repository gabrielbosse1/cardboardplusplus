#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUILD_DIR="${CBPP_NATIVE_TEST_BUILD_DIR:-/tmp/cbpp-native-test-build}"
mkdir -p "$BUILD_DIR"

if [ ! -f "$BUILD_DIR/opus/libopus.a" ]; then
    rm -rf "$BUILD_DIR/opus"
    cp -R "$REPO_ROOT/third_party/opus" "$BUILD_DIR/opus"
    make -C "$BUILD_DIR/opus" -f Makefile.unix -j"$(nproc)" libopus.a >/dev/null
fi

CXX_BIN="${CXX:-g++}"
"$CXX_BIN" \
    -std=c++17 \
    -Wall -Wextra -Werror \
    -O1 -g -fno-omit-frame-pointer \
    -fsanitize=address,undefined \
    -I"$REPO_ROOT/cardboardplusplus-android/src/main/jni" \
    -I"$REPO_ROOT/third_party/opus/include" \
    "$REPO_ROOT/cardboardplusplus-android/src/main/jni/VideoReceiver.cpp" \
    "$REPO_ROOT/cardboardplusplus-android/src/test/cpp/native_protocol_tests.cpp" \
    "$BUILD_DIR/opus/libopus.a" \
    -lpthread -lm \
    -o "$BUILD_DIR/native_protocol_tests"

ASAN_OPTIONS="detect_leaks=1:halt_on_error=1:strict_string_checks=1" \
UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1" \
    "$BUILD_DIR/native_protocol_tests"
