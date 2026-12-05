//! The advisor: a short list of measured findings about one topic.
//!
//! Two groups — **safety** and **performance** — and three rules.
//!
//! **A check fires on a measured outcome.** What the cluster reported, or what
//! the records show: the oldest record against `retention.ms`, bytes on disk
//! against the time they span, where recent writes landed. How a broker works
//! inside is at most the explanation, never the trigger, so the same check is
//! right on any broker that speaks the protocol. This module replaced a
//! profile-based advisor that reasoned from one implementation's source and
//! told a cluster holding thirteen-day-old records behind a one-day limit
//! that its quiet partitions needed no attention.
//!
//! **Nothing here needs a full-topic scan.** The inputs are [`Facts`]: the
//! metadata snapshot, one `DescribeConfigs`, one `DescribeLogDirs`, both ends
//! from `ListOffsets`, and the timestamp of one record at each end of each
//! partition. A scan, when one has been run, adds the checks that need a
//! payload — and is never a precondition for the rest.
//!
//! **A check says what became of it.** It found something ([`Finding`]), it
//! ran and found nothing ([`Passed`]), or an input it needs was missing
//! ([`Skipped`]). A check that does not apply to this topic — a compaction
//! check on a topic that does not compact — says nothing at all. A divisor
//! that can be zero yields "not measured", never a number.
//!
//! **Nothing here knows a Kafka version.** Every threshold is read from the
//! topic's own configuration or is a property of this module, which is rule 2.

mod checks;
mod measure;
mod units;

use serde::Serialize;
use utoipa::ToSchema;

use crate::analysis::TopicAnalysis;
use crate::dto::ConfigEntryDto;

pub use measure::{Measured, PartitionMeasure};

/// The configuration keys this module reasons about, spelled once.
mod key {
    pub const CLEANUP_POLICY: &str = "cleanup.policy";
    pub const RETENTION_MS: &str = "retention.ms";
    pub const RETENTION_BYTES: &str = "retention.bytes";
    pub const SEGMENT_MS: &str = "segment.ms";
    pub const SEGMENT_BYTES: &str = "segment.bytes";
    pub const MESSAGE_TIMESTAMP_TYPE: &str = "message.timestamp.type";
    pub const MIN_CLEANABLE_DIRTY_RATIO: &str = "min.cleanable.dirty.ratio";
    pub const MAX_COMPACTION_LAG_MS: &str = "max.compaction.lag.ms";
    pub const MIN_INSYNC_REPLICAS: &str = "min.insync.replicas";
    pub const UNCLEAN_LEADER_ELECTION: &str = "unclean.leader.election.enable";
}

/// Which of the two questions a check answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum Category {
    /// Operating it: what can be lost, and what can fill a disk.
    Safety,
    /// Getting more out of the cluster it runs on.
    Performance,
}

/// How much a finding asks of the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    /// Something measured is wrong now.
    Act,
    /// Nothing is failing; this would make it safer or faster.
    Consider,
}

/// The checks, by the stable name the UI and the acceptance run key on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum Check {
    /// Whether anything bounds the bytes this topic can hold.
    ByteCap,
    /// Whether records are gone by the time `retention.ms` says.
    RetentionMet,
    /// Whether the byte cap is large enough to act before twice itself.
    CapBelowSegment,
    /// Whether a broker can be lost without losing records or writes.
    Replication,
    /// Whether records are stamped ahead of the clock.
    FutureTimestamps,
    /// Whether compaction is keeping up with overwrites.
    Compaction,
    /// Whether writes use the partitions the topic has.
    PartitionSpread,
    /// Whether leadership is spread over the brokers.
    LeaderSpread,
    /// Whether segments roll at a sensible rate.
    SegmentRoll,
    /// How much of the disk is payload.
    RecordOverhead,
}

impl Check {
    /// The group this check belongs to.
    #[must_use]
    pub fn category(self) -> Category {
        match self {
            Self::ByteCap
            | Self::RetentionMet
            | Self::CapBelowSegment
            | Self::Replication
            | Self::FutureTimestamps
            | Self::Compaction => Category::Safety,
            Self::PartitionSpread
            | Self::LeaderSpread
            | Self::SegmentRoll
            | Self::RecordOverhead => Category::Performance,
        }
    }

    /// What the check is about, in a few words, for the two lists that name
    /// checks rather than describing findings.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::ByteCap => "disk bound",
            Self::RetentionMet => "retention is met",
            Self::CapBelowSegment => "byte cap against segment size",
            Self::Replication => "replication",
            Self::FutureTimestamps => "record timestamps",
            Self::Compaction => "compaction",
            Self::PartitionSpread => "partition use",
            Self::LeaderSpread => "leader spread",
            Self::SegmentRoll => "segment roll",
            Self::RecordOverhead => "record overhead",
        }
    }
}

/// Where a change is made.
///
/// A topic setting is one line; a producer setting is somebody else's
/// deployment; a reassignment is neither. Saying which is half the advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum Target {
    /// A topic configuration key.
    TopicConfig,
    /// The applications producing to the topic.
    Producer,
    /// The cluster: a reassignment or a leader election.
    Cluster,
}

/// One concrete change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// The setting, spelled as the broker spells it.
    pub setting: String,
    /// What is in force, with `(default)` where nobody set it. `None` when the
    /// broker did not report the key.
    pub current: Option<String>,
    /// What to set, as a person reads it.
    pub recommended: String,
    /// The same value as the broker takes it — bytes, milliseconds — for the
    /// line that gets copied. `None` where the change is not a single value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// One number a finding rests on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    /// What it is.
    pub label: String,
    /// The value, rendered.
    pub value: String,
}

impl Evidence {
    fn new(label: &str, value: impl Into<String>) -> Self {
        Self {
            label: label.to_owned(),
            value: value.into(),
        }
    }
}

/// Something to change, or to know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    /// Which check found it.
    pub check: Check,
    /// The check's group, carried so a client need not hold the mapping.
    pub category: Category,
    /// How much it asks.
    pub severity: Severity,
    /// Where the change is made.
    pub target: Target,
    /// One sentence, with the measured numbers in it.
    pub title: String,
    /// Why it matters and what the change does. One paragraph.
    pub detail: String,
    /// The change, where there is a single one to make.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
    /// The numbers behind the title.
    pub evidence: Vec<Evidence>,
    /// The partitions the evidence came from, where it came from some of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub partitions: Vec<i32>,
    /// Whether a finished analysis went into this.
    ///
    /// The analysis lives in a browser, so the advice route cannot see it and
    /// the analysis route can. A client holding both answers shows this one
    /// in place of the same check's scan-less outcome — a rule over this flag
    /// and the check name, so it never has to read a finding to merge two.
    pub from_analysis: bool,
}

/// A check that ran and found nothing to change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Passed {
    /// Which check.
    pub check: Check,
    /// Its group.
    pub category: Category,
    /// Its name.
    pub label: String,
    /// What it saw, in a phrase — the number that made it pass.
    pub note: String,
    /// Whether a finished analysis went into this. See [`Finding`].
    pub from_analysis: bool,
}

/// A check that could not run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Skipped {
    /// Which check.
    pub check: Check,
    /// Its group.
    pub category: Category,
    /// Its name.
    pub label: String,
    /// The input that was missing.
    pub reason: String,
}

/// What became of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Found(Finding),
    Passed(Check, String),
    Skipped(Check, String),
}

/// One partition, as the cluster reported it.
///
/// Every measurement is optional and independently so: a log-dirs fan-out
/// that lost a broker, a partition whose end read timed out and an empty
/// partition are three different absences, and each narrows the evidence
/// rather than voiding it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionFacts {
    /// The partition index.
    pub partition: i32,
    /// Its leader, when it has one.
    pub leader: Option<i32>,
    /// Its replicas, preferred first.
    pub replicas: Vec<i32>,
    /// Bytes on disk, the leader's copy.
    pub bytes: Option<i64>,
    /// The first offset the log still holds.
    pub earliest: Option<i64>,
    /// The log end.
    pub latest: Option<i64>,
    /// The timestamp of the oldest retained record, epoch milliseconds.
    pub oldest_ms: Option<i64>,
    /// The timestamp of the newest record.
    pub newest_ms: Option<i64>,
}

impl PartitionFacts {
    /// A partition nothing has been measured on yet.
    #[must_use]
    pub fn new(partition: i32) -> Self {
        Self {
            partition,
            leader: None,
            replicas: Vec::new(),
            bytes: None,
            earliest: None,
            latest: None,
            oldest_ms: None,
            newest_ms: None,
        }
    }

    /// Who leads it and who holds it.
    #[must_use]
    pub fn with_placement(
        mut self,
        leader: Option<i32>,
        replicas: impl IntoIterator<Item = i32>,
    ) -> Self {
        self.leader = leader;
        self.replicas = replicas.into_iter().collect();
        self
    }

    /// Bytes on disk, the leader's copy.
    #[must_use]
    pub fn with_maybe_bytes(mut self, bytes: Option<i64>) -> Self {
        self.bytes = bytes;
        self
    }

    /// Both ends of the log.
    #[must_use]
    pub fn with_maybe_offsets(mut self, earliest: Option<i64>, latest: Option<i64>) -> Self {
        self.earliest = earliest;
        self.latest = latest;
        self
    }

    /// The timestamps of the record at each end.
    #[must_use]
    pub fn with_maybe_timestamps(mut self, oldest_ms: Option<i64>, newest_ms: Option<i64>) -> Self {
        self.oldest_ms = oldest_ms;
        self.newest_ms = newest_ms;
        self
    }
}

/// Everything the advisor reasons from.
#[derive(Debug, Clone)]
pub struct Facts<'a> {
    topic: &'a str,
    now_ms: i64,
    brokers: usize,
    partitions: Vec<PartitionFacts>,
    entries: &'a [ConfigEntryDto],
    scan: Option<&'a TopicAnalysis>,
}

impl<'a> Facts<'a> {
    /// The facts about one topic, as of `now_ms`.
    ///
    /// `entries` is the topic's configuration and may be empty: a describe
    /// that did not answer leaves the checks that read it skipped, each
    /// naming the key it could not find.
    #[must_use]
    pub fn new(
        topic: &'a str,
        now_ms: i64,
        brokers: usize,
        partitions: Vec<PartitionFacts>,
        entries: &'a [ConfigEntryDto],
    ) -> Self {
        Self {
            topic,
            now_ms,
            brokers,
            partitions,
            entries,
            scan: None,
        }
    }

    /// A finished analysis of the same topic, which adds the checks that need
    /// a payload.
    #[must_use]
    pub fn with_maybe_scan(mut self, scan: Option<&'a TopicAnalysis>) -> Self {
        self.scan = scan;
        self
    }
}

/// The advisor's whole answer for one topic.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Advice {
    /// The topic.
    pub topic: String,
    /// When the facts were read, epoch milliseconds.
    pub measured_at: i64,
    /// The measurements every finding below rests on.
    pub measured: Measured,
    /// What to change, worst first within each group.
    pub findings: Vec<Finding>,
    /// The checks that ran and found nothing.
    pub passed: Vec<Passed>,
    /// The checks an input was missing for.
    pub skipped: Vec<Skipped>,
}

impl Advice {
    /// Run every check over `facts`.
    #[must_use]
    pub fn build(facts: &Facts<'_>) -> Self {
        let measured = Measured::of(facts);

        let mut findings = Vec::new();
        let mut passed = Vec::new();
        let mut skipped = Vec::new();
        for outcome in checks::all(facts, &measured) {
            match outcome {
                Outcome::Found(finding) => findings.push(finding),
                Outcome::Passed(check, note) => passed.push(Passed {
                    check,
                    category: check.category(),
                    label: check.label().to_owned(),
                    note,
                    // The two checks that cannot pass without one.
                    from_analysis: matches!(check, Check::RecordOverhead | Check::Compaction),
                }),
                Outcome::Skipped(check, reason) => skipped.push(Skipped {
                    check,
                    category: check.category(),
                    label: check.label().to_owned(),
                    reason,
                }),
            }
        }
        // Stable, so a finding that moves between two reads is a change in
        // the topic and not in the sort.
        findings.sort_by_key(|found| found.severity == Severity::Consider);

        Self {
            topic: facts.topic.to_owned(),
            measured_at: facts.now_ms,
            measured,
            findings,
            passed,
            skipped,
        }
    }
}

// ---------------------------------------------------------------------------
// Reading the configuration
// ---------------------------------------------------------------------------

fn entry<'a>(entries: &'a [ConfigEntryDto], name: &str) -> Option<&'a ConfigEntryDto> {
    entries.iter().find(|found| found.name == name)
}

/// A numeric setting's effective value.
///
/// `None` covers "not reported", "redacted" and "not a number" alike: all
/// three mean this module cannot reason about it, and inventing a default
/// here would be a version table by another name.
fn number(entries: &[ConfigEntryDto], name: &str) -> Option<i64> {
    entry(entries, name)?.value.as_deref()?.trim().parse().ok()
}

fn text<'a>(entries: &'a [ConfigEntryDto], name: &str) -> Option<&'a str> {
    entry(entries, name)?.value.as_deref()
}

/// Whether the value is a real limit rather than "unlimited".
///
/// Brokers spell unlimited as a negative, and every check wants to skip that
/// case rather than compare against it.
fn limit(value: Option<i64>) -> Option<i64> {
    value.filter(|found| *found > 0)
}

/// The cleanup policy, as the two things it can say at once: deletes, compacts.
///
/// `None` when the broker did not report the key. Assuming `delete` there
/// would put a retention finding on a topic this module knows nothing about.
fn policy(entries: &[ConfigEntryDto]) -> Option<(bool, bool)> {
    let raw = text(entries, key::CLEANUP_POLICY)?;
    let mut deletes = false;
    let mut compacts = false;
    for part in raw.split(',') {
        match part.trim() {
            "delete" => deletes = true,
            "compact" => compacts = true,
            _ => {}
        }
    }
    Some((deletes, compacts))
}

/// A setting's value as a person reads it, with `(default)` where nobody set
/// it. `None` when the broker did not report the key.
fn current(
    entries: &[ConfigEntryDto],
    name: &str,
    render: impl Fn(i64) -> String,
) -> Option<String> {
    let found = entry(entries, name)?;
    let rendered = match found.value.as_deref()?.trim().parse::<i64>() {
        Ok(value) => render(value),
        Err(_) => found.value.clone()?,
    };
    Some(if found.is_explicit {
        rendered
    } else {
        format!("{rendered} (default)")
    })
}

#[cfg(test)]
mod tests;
