//! How long changes are kept: one default, with overrides per source.

use std::str::FromStr;

use tidemark_core::Source;
use time::{Duration, OffsetDateTime};

/// The longest retention a source may have, about ten years.
const MAX_DAYS: u16 = 3650;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retention {
    default_days: u16,
    by_source: Vec<SourceDays>,
}

/// One `--source-retention` entry, such as `kubernetes=30`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceDays {
    source: Source,
    days: u16,
}

/// When changes from each source start being kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cutoffs {
    pub default: OffsetDateTime,
    pub by_source: Vec<(Source, OffsetDateTime)>,
}

impl Cutoffs {
    pub fn of(&self, source: Source) -> OffsetDateTime {
        self.by_source
            .iter()
            .find(|(s, _)| *s == source)
            .map_or(self.default, |(_, cutoff)| *cutoff)
    }
}

impl Retention {
    pub fn new(default_days: u16, overrides: &[SourceDays]) -> anyhow::Result<Self> {
        for (index, entry) in overrides.iter().enumerate() {
            anyhow::ensure!(
                overrides[..index]
                    .iter()
                    .all(|earlier| earlier.source != entry.source),
                "--source-retention names {} twice",
                wire_name(entry.source)
            );
        }
        Ok(Self {
            default_days,
            by_source: overrides.to_vec(),
        })
    }

    pub fn days(&self, source: Source) -> u16 {
        self.by_source
            .iter()
            .find(|entry| entry.source == source)
            .map_or(self.default_days, |entry| entry.days)
    }

    pub fn cutoffs(&self, now: OffsetDateTime) -> Cutoffs {
        let before = |days: u16| now - Duration::days(days.into());
        Cutoffs {
            default: before(self.default_days),
            by_source: self
                .by_source
                .iter()
                .map(|entry| (entry.source, before(entry.days)))
                .collect(),
        }
    }
}

impl FromStr for SourceDays {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (source, days) = text
            .split_once('=')
            .ok_or_else(|| format!("{text:?} is not SOURCE=DAYS, such as kubernetes=30"))?;
        let source: Source =
            serde_json::from_value(serde_json::Value::String(source.trim().into())).map_err(
                |_| format!("{source:?} is not a source, such as kubernetes, cloudtrail or gitlab"),
            )?;
        let days: u16 = days
            .trim()
            .parse()
            .ok()
            .filter(|days| (1..=MAX_DAYS).contains(days))
            .ok_or_else(|| format!("{days:?} is not a number of days from 1 to {MAX_DAYS}"))?;
        Ok(Self { source, days })
    }
}

fn wire_name(source: Source) -> String {
    serde_json::to_value(source)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    #[test]
    fn overrides_replace_the_default_for_their_source() {
        let overrides = [
            "kubernetes=30".parse().unwrap(),
            "cloudtrail = 180".parse().unwrap(),
        ];
        let retention = Retention::new(90, &overrides).unwrap();
        assert_eq!(retention.days(Source::Kubernetes), 30);
        assert_eq!(retention.days(Source::Cloudtrail), 180);
        assert_eq!(retention.days(Source::Gitlab), 90);

        let now = datetime!(2026-12-30 00:00 UTC);
        let cutoffs = retention.cutoffs(now);
        assert_eq!(cutoffs.default, datetime!(2026-10-01 00:00 UTC));
        assert_eq!(
            cutoffs.of(Source::Kubernetes),
            datetime!(2026-11-30 00:00 UTC)
        );
        assert_eq!(cutoffs.of(Source::Gitlab), cutoffs.default);
    }

    #[test]
    fn bad_entries_are_refused() {
        let err = |text: &str| text.parse::<SourceDays>().unwrap_err();
        assert!(err("kubernetes").contains("SOURCE=DAYS"));
        assert!(err("kubernets=30").contains("is not a source"));
        assert!(err("kubernetes=0").contains("from 1 to 3650"));
        assert!(err("kubernetes=lots").contains("from 1 to 3650"));
        let twice = ["gitlab=1".parse().unwrap(), "gitlab=2".parse().unwrap()];
        let err = Retention::new(90, &twice).unwrap_err();
        assert_eq!(err.to_string(), "--source-retention names gitlab twice");
    }
}
