//! Engine information exposed to the app.

/// Engine name and version string from `synk-core`.
#[flutter_rust_bridge::frb(sync)]
pub fn engine_version() -> String {
    synk_core::engine_version()
}

/// Called once by `RustLib.init()` on the Dart side.
#[flutter_rust_bridge::frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}

#[cfg(test)]
mod tests {
    #[test]
    fn engine_version_comes_from_core() {
        assert_eq!(super::engine_version(), synk_core::engine_version());
    }
}
