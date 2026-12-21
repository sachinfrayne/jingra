//! jingra: measure recall against speed for Qdrant collections and query settings.
//! See SPEC.md for what it does.

pub mod cli;
pub mod experiment;
pub mod ingest;
pub mod ledger;
pub mod measure;
pub mod qdrant;
pub mod report;
pub mod score;
pub mod source;

/// Version shown in the banner and stored in records: `JINGRA_VERSION` if set and not blank,
/// else the package version (SPEC 4).
pub fn version() -> String {
    version_from(std::env::var("JINGRA_VERSION").ok())
}

fn version_from(env: Option<String>) -> String {
    match env {
        Some(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => env!("CARGO_PKG_VERSION").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::version_from;

    #[test]
    fn version_uses_override_only_when_not_blank() {
        assert_eq!(version_from(None), env!("CARGO_PKG_VERSION"));
        assert_eq!(version_from(Some("  ".into())), env!("CARGO_PKG_VERSION"));
        assert_eq!(version_from(Some("2.0.0-dev".into())), "2.0.0-dev");
    }
}
