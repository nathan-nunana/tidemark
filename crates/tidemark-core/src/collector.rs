//! The trait every collector implements.

use time::OffsetDateTime;

use crate::{IncomingChange, Source};

/// Turns what a source delivers into changes. Where records come from, such
/// as a Kubernetes watch or a webhook, stays with the caller, so a collector
/// can be tested against recorded records alone.
pub trait Collector {
    /// One thing the source delivers: a watch event or a webhook body.
    type Record;

    /// The source every change from this collector names.
    const SOURCE: Source;

    /// The changes in `record`, which may be none. `now` is when it arrived.
    fn collect(&mut self, record: Self::Record, now: OffsetDateTime) -> Vec<IncomingChange>;
}

/// `text` as a revision if it is a full 40-character commit SHA, lowercased.
#[must_use]
pub fn commit_sha(text: &str) -> Option<String> {
    (text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| text.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::commit_sha;

    #[test]
    fn commit_sha_takes_only_full_hex_shas() {
        let sha = "279484C09FBE69EDEDFCED8C1BB6E6D24616B468";
        assert_eq!(commit_sha(sha), Some(sha.to_ascii_lowercase()));
        for not in [
            "279484c0",
            "v1.4.3",
            "",
            &format!("{sha}0"),
            &sha.replace('C', "g"),
        ] {
            assert_eq!(commit_sha(not), None, "{not}");
        }
    }
}
