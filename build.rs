// SPDX-License-Identifier: GPL-2.0-or-later
//! Generates the typed `res::` constants for `resource/`: <https://daybrite.dev/docs/how-to/resources>
fn main() {
    // cpal's Android backend links libaaudio, which only exists in the NDK
    // sysroot from API 26, while Day links the cdylib against API 24
    // (ANDROID_MIN_SDK in day-cli). Allow the AAudio symbols to stay
    // undefined at link time; they resolve on API 26+ devices at load.
    // Playback on API 24-25 would fail to load the library, so the app
    // effectively needs Android 8+ for audio.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-arg=-Wl,--allow-shlib-undefined");
    }
    day_build::prebuild_project().expect("day-build: prebuild");
}
