//! Synk transfer engine: identity, connections, chunking, verification,
//! resume, compression, and route selection.

pub mod net;
pub mod tree;

/// Human-readable engine name and version, e.g. `"Synk engine 0.1.0"`.
pub fn engine_version() -> String {
    format!("Synk engine {}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_version_includes_crate_version() {
        assert_eq!(
            engine_version(),
            format!("Synk engine {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
