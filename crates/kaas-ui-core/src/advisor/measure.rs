//! What the facts measure: flow, age, and where the writes went.
//!
//! **Flow is bytes on disk over the time they span.** A partition holding
//! 34 MiB whose oldest record is 36 hours older than its newest took those
//! bytes in over 36 hours. That needs no scan and no timestamp index — two
//! record reads and one `DescribeLogDirs` — and it is in on-disk bytes, which
//! is the unit `retention.bytes` and `segment.bytes` count.
//!
//! It assumes flow was even across the span, and it is labelled as that
//! wherever it is shown. What it deliberately does *not* do is divide the
//! topic's bytes by the topic's first-to-last timestamp: retention deletes
//! from the middle of that window whenever writes move between partitions,
//! and the profile advisor this replaced reported a sixth of the true rate
//! on exactly such a topic.
//!
//! Two figures come out of it. **Bytes per day** for the topic sums, per
//! partition, the share of its span that falls inside the last 24 hours — so
//! partitions that were busy last week and are idle now contribute nothing.
//! **Window bytes** per partition is what `retention.ms` settles at, which is
//! the number a byte cap is sized from.

use serde::Serialize;
use utoipa::ToSchema;

use super::units::{i64_to_f64, to_i64};
use super::{Facts, PartitionFacts, key, limit, number};

const SECOND_MS: i64 = 1_000;
const MINUTE_MS: i64 = 60 * SECOND_MS;
pub(super) const DAY_MS: i64 = 24 * 60 * MINUTE_MS;

/// The shortest span a rate is derived from.
///
/// Below this the two timestamps are a batch apart and the quotient is a
/// producer's burst, not a topic's flow.
const MIN_SPAN_MS: i64 = MINUTE_MS;

/// The shortest history a live partition's flow is projected forward from.
const MIN_HISTORY_MS: i64 = 10 * MINUTE_MS;

/// How recently a partition must have been written to count as live, at least.
const LIVE_FLOOR_MS: i64 = 5 * MINUTE_MS;

/// A partition counts as in use when it holds at least one part in this many
/// of the bytes being compared.
const IN_USE_ONE_IN: i64 = 100;

/// One partition's measurements.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PartitionMeasure {
    /// The partition.
    pub partition: i32,
    /// Bytes on disk, the leader's copy.
    pub bytes: Option<i64>,
    /// Records retained: the log end less the log start.
    pub records: Option<i64>,
    /// The oldest retained record's timestamp, epoch milliseconds.
    pub oldest_ms: Option<i64>,
    /// The newest record's timestamp.
    pub newest_ms: Option<i64>,
    /// Bytes per second across the span the retained records cover.
    ///
    /// `None` when the span is too short to be a rate, or a measurement it
    /// divides was missing.
    pub bytes_per_sec: Option<f64>,
    /// Bytes written in the last 24 hours, estimated from the flow.
    pub recent_bytes: Option<i64>,
    /// Whether it has been written to recently enough for its flow to be
    /// projected forward.
    pub live: bool,
}

impl PartitionMeasure {
    fn of(facts: &PartitionFacts, now_ms: i64) -> Self {
        let records = match (facts.earliest, facts.latest) {
            (Some(low), Some(high)) if high >= low => Some(high - low),
            _ => None,
        };
        let span = span_ms(facts);
        let bytes_per_sec = match (facts.bytes, span) {
            (Some(bytes), Some(span)) if bytes > 0 && span >= MIN_SPAN_MS => {
                Some(i64_to_f64(bytes) / (i64_to_f64(span) / 1000.0))
            }
            _ => None,
        };
        let live = facts.newest_ms.is_some_and(|newest| {
            let idle = now_ms.saturating_sub(newest).max(0);
            idle <= LIVE_FLOOR_MS.max(span.unwrap_or(0) / 10)
        });

        Self {
            partition: facts.partition,
            bytes: facts.bytes,
            records,
            oldest_ms: facts.oldest_ms,
            newest_ms: facts.newest_ms,
            bytes_per_sec,
            recent_bytes: facts
                .bytes
                .and_then(|bytes| within_last_day(bytes, facts, now_ms)),
            live,
        }
    }

    /// The time the retained records span.
    pub(super) fn span_ms(&self) -> Option<i64> {
        match (self.oldest_ms, self.newest_ms) {
            (Some(oldest), Some(newest)) if newest > oldest => Some(newest - oldest),
            _ => None,
        }
    }

    /// What this partition settles at under a time limit of `retention_ms`.
    ///
    /// A live partition's flow is projected across the window, which is what
    /// makes the answer right for a topic younger than its retention. A quiet
    /// one is never projected: bytes written in two minutes a week ago say
    /// nothing about a day, and multiplying them out is how a burst becomes a
    /// terabyte recommendation.
    pub(super) fn window_bytes(&self, retention_ms: i64) -> Option<i64> {
        let bytes = self.bytes?;
        let span = self.span_ms();
        if self.live
            && let (Some(rate), Some(span)) = (self.bytes_per_sec, span)
            && span >= MIN_HISTORY_MS
        {
            return to_i64(rate * (i64_to_f64(retention_ms) / 1000.0));
        }
        match span {
            Some(span) if span > retention_ms => scale(bytes, retention_ms, span),
            _ => Some(bytes),
        }
    }
}

fn span_ms(facts: &PartitionFacts) -> Option<i64> {
    match (facts.oldest_ms, facts.newest_ms) {
        (Some(oldest), Some(newest)) if newest > oldest => Some(newest - oldest),
        _ => None,
    }
}

/// `value × part ÷ whole`, in floats so the product cannot overflow.
fn scale(value: i64, part: i64, whole: i64) -> Option<i64> {
    if whole <= 0 {
        return None;
    }
    to_i64(i64_to_f64(value) * (i64_to_f64(part) / i64_to_f64(whole)))
}

/// The share of `amount` that falls inside the 24 hours before `now_ms`,
/// assuming it was spread evenly between the partition's two timestamps.
fn within_last_day(amount: i64, facts: &PartitionFacts, now_ms: i64) -> Option<i64> {
    let newest = facts.newest_ms?;
    let since = now_ms.saturating_sub(DAY_MS);
    let Some(span) = span_ms(facts) else {
        // One record, or two with the same stamp: all of it is where that
        // stamp is.
        return Some(if newest >= since { amount } else { 0 });
    };
    let oldest = facts.oldest_ms?;
    // A record stamped ahead of the clock is clamped to it — the window ends
    // now, whatever a producer's clock says.
    let overlap = newest
        .min(now_ms)
        .saturating_sub(oldest.max(since))
        .clamp(0, span);
    scale(amount, overlap, span)
}

/// How the bytes are spread over the partitions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Spread {
    /// Whether the bytes compared are the last day's writes. When nothing was
    /// written in the last day they are the retained bytes instead.
    pub recent: bool,
    /// The bytes compared.
    pub total: i64,
    /// Partitions holding a meaningful share of them.
    pub in_use: usize,
    /// The number of equally loaded partitions that would carry the same
    /// concentration — the inverse of the sum of squared shares. Three
    /// partitions with everything on one is 1; evenly loaded is 3.
    pub effective: f64,
}

/// What the facts measure, for the topic as a whole.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Measured {
    /// Partitions, from metadata.
    pub partitions: usize,
    /// The smallest replica count across them.
    pub replication_factor: usize,
    /// Brokers in the cluster.
    pub brokers: usize,
    /// Bytes on disk for one copy — the leaders' copies, summed over the
    /// partitions a broker answered for.
    pub bytes: Option<i64>,
    /// Records retained.
    pub records: Option<i64>,
    /// Bytes written in the last 24 hours, estimated.
    ///
    /// Each partition's bytes over the time its records span, counted for the
    /// part of that span inside the last day. An estimate that assumes flow
    /// was even across each partition's span.
    pub bytes_per_day: Option<i64>,
    /// Records written in the last 24 hours, estimated the same way.
    pub records_per_day: Option<i64>,
    /// The longest span any partition's flow rests on, milliseconds.
    pub history_ms: Option<i64>,
    /// How old the oldest retained record is, milliseconds.
    pub oldest_age_ms: Option<i64>,
    /// `retention.ms`, when it is a limit.
    pub retention_ms: Option<i64>,
    /// `retention.bytes` per partition, when it is a limit.
    pub retention_bytes: Option<i64>,
    /// Partitions that took a meaningful share of the writes.
    pub partitions_in_use: Option<usize>,
    /// Whether that count is over the last day's writes. `false` means nothing
    /// was written in the last day and it is over the retained bytes.
    pub in_use_is_recent: bool,
    /// Whether a finished analysis was available, which is what the checks
    /// that need a payload wait for.
    pub with_analysis: bool,
    /// Which clock stamped the records, where an analysis measured it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock: Option<String>,
    /// The same, per partition.
    pub per_partition: Vec<PartitionMeasure>,
}

impl Measured {
    /// Derive the measurements from the facts.
    #[must_use]
    pub fn of(facts: &Facts<'_>) -> Self {
        let per_partition: Vec<PartitionMeasure> = facts
            .partitions
            .iter()
            .map(|partition| PartitionMeasure::of(partition, facts.now_ms))
            .collect();

        let records_per_day =
            sum(facts
                .partitions
                .iter()
                .zip(&per_partition)
                .map(|(partition, measure)| {
                    measure
                        .records
                        .and_then(|records| within_last_day(records, partition, facts.now_ms))
                }));
        let oldest = per_partition
            .iter()
            .filter_map(|measure| measure.oldest_ms)
            .min();

        let mut measured = Self {
            partitions: facts.partitions.len(),
            replication_factor: facts
                .partitions
                .iter()
                .map(|partition| partition.replicas.len())
                .min()
                .unwrap_or(0),
            brokers: facts.brokers,
            bytes: sum(per_partition.iter().map(|measure| measure.bytes)),
            records: sum(per_partition.iter().map(|measure| measure.records)),
            bytes_per_day: sum(per_partition.iter().map(|measure| measure.recent_bytes)),
            records_per_day,
            history_ms: per_partition
                .iter()
                .filter_map(PartitionMeasure::span_ms)
                .max(),
            oldest_age_ms: oldest.map(|found| facts.now_ms.saturating_sub(found).max(0)),
            retention_ms: limit(number(facts.entries, key::RETENTION_MS)),
            retention_bytes: limit(number(facts.entries, key::RETENTION_BYTES)),
            partitions_in_use: None,
            in_use_is_recent: false,
            with_analysis: facts.scan.is_some(),
            clock: facts.scan.and_then(|scan| scan.clock.clone()),
            per_partition,
        };
        if let Some(spread) = measured.spread() {
            measured.partitions_in_use = Some(spread.in_use);
            measured.in_use_is_recent = spread.recent;
        }
        measured
    }

    /// How the bytes are spread over the partitions.
    ///
    /// Over the last day's writes when there were any, because that is what a
    /// producer is doing now; over the retained bytes otherwise.
    pub(super) fn spread(&self) -> Option<Spread> {
        let recent: Vec<i64> = self
            .per_partition
            .iter()
            .map(|measure| measure.recent_bytes.unwrap_or(0))
            .collect();
        let retained: Vec<i64> = self
            .per_partition
            .iter()
            .map(|measure| measure.bytes.unwrap_or(0))
            .collect();
        let total = |amounts: &[i64]| amounts.iter().copied().fold(0i64, i64::saturating_add);

        let (amounts, is_recent) = if total(&recent) > 0 {
            (recent, true)
        } else {
            (retained, false)
        };
        let whole = total(&amounts);
        if whole <= 0 {
            return None;
        }
        let concentration: f64 = amounts
            .iter()
            .map(|amount| {
                let share = i64_to_f64(*amount) / i64_to_f64(whole);
                share * share
            })
            .sum();
        Some(Spread {
            recent: is_recent,
            total: whole,
            in_use: amounts
                .iter()
                .filter(|amount| amount.saturating_mul(IN_USE_ONE_IN) >= whole)
                .count(),
            effective: if concentration > 0.0 {
                1.0 / concentration
            } else {
                0.0
            },
        })
    }

    /// The partition a byte cap has to be sized for: the one that settles
    /// largest under `retention_ms`.
    pub(super) fn largest_window(&self, retention_ms: i64) -> Option<(&PartitionMeasure, i64)> {
        self.per_partition
            .iter()
            .filter_map(|measure| Some((measure, measure.window_bytes(retention_ms)?)))
            .max_by_key(|(_, bytes)| *bytes)
    }

    /// The fastest flow into any partition still being written.
    pub(super) fn busiest_flow(&self) -> Option<f64> {
        self.per_partition
            .iter()
            .filter(|measure| measure.live)
            .filter_map(|measure| measure.bytes_per_sec)
            .fold(None, |best: Option<f64>, rate| {
                Some(best.map_or(rate, |found| found.max(rate)))
            })
    }
}

/// The sum of what was measured, or `None` when nothing was.
///
/// A sum over the partitions that answered is a smaller number than the
/// topic's, and the measurements beside it say how many answered — but a sum
/// over none of them is not zero, it is absent.
fn sum(values: impl Iterator<Item = Option<i64>>) -> Option<i64> {
    values.fold(None, |total, value| match (total, value) {
        (Some(total), Some(value)) => Some(total.saturating_add(value)),
        (None, found) | (found, None) => found,
    })
}
