//! The checks.
//!
//! Each is one function that pushes at most a few [`Outcome`]s: a finding, a
//! pass with the number that made it pass, or a skip naming the missing
//! input. A check that does not apply to this topic pushes nothing.
//!
//! The thresholds are this module's, stated once each and as integers:
//! `as_conversions` is denied at the workspace root, and a ratio written as a
//! float is one keystroke from a literal the version grep reads as a release.

use std::collections::BTreeMap;

use super::measure::{DAY_MS, Measured};
use super::units::{
    human_bytes, human_ms, i64_to_f64, round_to_power_of_two, round_up_to_multiple, to_f64, to_i64,
};
use super::{
    Change, Check, Evidence, Facts, Finding, Outcome, Severity, Target, current, entry, key, limit,
    number, policy, text,
};

const KIB: i64 = 1024;
const MIB: i64 = KIB * KIB;
const GIB: i64 = KIB * MIB;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

/// A byte cap is this many normal windows, so it never deletes what
/// `retention.ms` would have kept.
const CAP_WINDOWS: i64 = 2;

/// A byte cap is at least this many segments, so the worst case — the cap
/// plus one open segment — stays within half of the cap again.
const CAP_MIN_SEGMENTS: i64 = 2;

/// A record is "past retention" once it is older than `retention.ms` by more
/// than a quarter, written as age × 4 > limit × 5.
const OVERSHOOT: (i64, i64) = (4, 5);

/// …and by at least this long, so a one-minute limit is not judged on the
/// broker's own deletion cadence.
const OVERSHOOT_FLOOR_MS: i64 = 10 * MINUTE_MS;

/// How far past its limit the oldest record is before the finding says act.
const OVERSHOOT_ACT_TIMES: i64 = 2;

/// The roll recommended for a topic that misses its retention: a tenth of the
/// window, rounded down to a duration a person would type.
const ROLL_FRACTION: i64 = 10;

/// How far ahead of the clock a timestamp is before it is called the future.
const FUTURE_TOLERANCE_MS: i64 = 5 * MINUTE_MS;

/// A segment filling faster than this is rolling too often.
const FAST_FILL_MS: i64 = 5 * MINUTE_MS;

/// The largest `segment.bytes` this module recommends: a size every broker
/// accepts, and the one most of them start from.
const SEGMENT_CEILING: i64 = GIB;

/// The least a topic must hold before its spread or its overhead is judged.
const MIN_BYTES_TO_JUDGE: i64 = MIB;
const MIN_RECORDS_TO_JUDGE: u64 = 1_000;

/// How much of the topic an analysis must have read before a ratio taken
/// from it is treated as the topic's.
const SCAN_SHARE_TO_JUDGE: f64 = 0.9;

/// Durations a person types, for a recommended roll.
const TYPABLE_MS: [i64; 11] = [
    MINUTE_MS,
    5 * MINUTE_MS,
    10 * MINUTE_MS,
    15 * MINUTE_MS,
    30 * MINUTE_MS,
    HOUR_MS,
    2 * HOUR_MS,
    6 * HOUR_MS,
    12 * HOUR_MS,
    DAY_MS,
    7 * DAY_MS,
];

/// Run every check, safety first.
pub(super) fn all(facts: &Facts<'_>, measured: &Measured) -> Vec<Outcome> {
    let mut out = Vec::new();
    retention_met(facts, measured, &mut out);
    byte_cap(facts, measured, &mut out);
    cap_below_segment(facts, measured, &mut out);
    replication(facts, measured, &mut out);
    future_timestamps(facts, measured, &mut out);
    compaction(facts, &mut out);
    partition_spread(facts, measured, &mut out);
    leader_spread(facts, measured, &mut out);
    segment_roll(facts, measured, &mut out);
    record_overhead(facts, measured, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Safety
// ---------------------------------------------------------------------------

/// Whether records are gone by the time `retention.ms` says.
///
/// Measured on the records themselves: the oldest one's age against the
/// limit. Nothing here infers it from how a broker deletes, which is the
/// whole reason it is right on more than one of them.
fn retention_met(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::RetentionMet;
    let Some((deletes, _)) = policy(facts.entries) else {
        out.push(not_reported(check, key::CLEANUP_POLICY));
        return;
    };
    if !deletes {
        return;
    }
    if entry(facts.entries, key::RETENTION_MS).is_none() {
        out.push(not_reported(check, key::RETENTION_MS));
        return;
    }
    let Some(retention) = measured.retention_ms else {
        return;
    };

    // (partition, age of its oldest record, whether it has been quiet for
    // longer than the limit itself)
    let aged: Vec<(i32, i64, bool)> = measured
        .per_partition
        .iter()
        .filter_map(|partition| {
            let age = facts.now_ms.saturating_sub(partition.oldest_ms?);
            let quiet = partition
                .newest_ms
                .is_some_and(|newest| facts.now_ms.saturating_sub(newest) > retention);
            Some((partition.partition, age, quiet))
        })
        .collect();
    let Some(worst) = aged.iter().map(|(_, age, _)| *age).max() else {
        out.push(if measured.records == Some(0) {
            Outcome::Passed(check, "the topic holds no records".to_owned())
        } else {
            Outcome::Skipped(check, "no record timestamps were read".to_owned())
        });
        return;
    };

    let past: Vec<&(i32, i64, bool)> = aged
        .iter()
        .filter(|(_, age, _)| {
            age.saturating_mul(OVERSHOOT.0) > retention.saturating_mul(OVERSHOOT.1)
                && age.saturating_sub(retention) >= OVERSHOOT_FLOOR_MS
        })
        .collect();
    if past.is_empty() {
        out.push(Outcome::Passed(
            check,
            format!(
                "the oldest record is {} old against a limit of {}",
                human_ms(worst),
                human_ms(retention)
            ),
        ));
        return;
    }

    let segment_ms = limit(number(facts.entries, key::SEGMENT_MS));
    let segment_bytes = limit(number(facts.entries, key::SEGMENT_BYTES));
    let roll = typable(retention / ROLL_FRACTION);
    let change = (entry(facts.entries, key::SEGMENT_MS).is_some()
        && segment_ms.is_none_or(|found| found > roll))
    .then(|| Change {
        setting: key::SEGMENT_MS.to_owned(),
        current: current(facts.entries, key::SEGMENT_MS, human_ms),
        recommended: human_ms(roll),
        value: Some(roll.to_string()),
    });

    let fill = segment_bytes
        .zip(measured.busiest_flow())
        .and_then(|(bytes, flow)| fill_ms(bytes, flow));
    let quiet = past.iter().filter(|(_, _, quiet)| *quiet).count();

    let mut evidence = vec![
        Evidence::new("oldest record", format!("{} old", human_ms(worst))),
        Evidence::new(
            "`retention.ms`",
            current(facts.entries, key::RETENTION_MS, human_ms).unwrap_or_default(),
        ),
        Evidence::new(
            "partitions past the limit",
            format!("{} of {}", past.len(), aged.len()),
        ),
    ];
    if let Some(found) = current(facts.entries, key::SEGMENT_MS, human_ms) {
        evidence.push(Evidence::new("`segment.ms`", found));
    }
    if let Some(found) = current(facts.entries, key::SEGMENT_BYTES, human_bytes) {
        evidence.push(Evidence::new(
            "`segment.bytes`",
            match fill {
                Some(fill) => format!("{found}, about {} of flow", human_ms(fill)),
                None => found,
            },
        ));
    }
    if let Some(clock) = text(facts.entries, key::MESSAGE_TIMESTAMP_TYPE) {
        evidence.push(Evidence::new("timestamps", clock));
    }

    let mut detail = "A broker deletes whole closed segments, so a record goes only after the \
                      segment holding it has closed. A segment closes when it reaches \
                      `segment.bytes` or `segment.ms`, whichever comes first, and that is checked \
                      when a record arrives."
        .to_owned();
    if change.is_some() {
        detail.push_str(&format!(
            " A `segment.ms` of {} closes segments in time on every partition still being \
             written to, and lets a record outlive the limit by about a tenth of it at most.",
            human_ms(roll)
        ));
    } else {
        detail.push_str(
            " `segment.ms` is already short against the limit, so the roll is not what is \
             holding these records.",
        );
    }
    if quiet > 0 {
        detail.push_str(&format!(
            " {} received nothing for longer than the limit itself: on this cluster a quiet \
             partition keeps its last segment until its next record arrives.",
            match (quiet, past.len()) {
                (1, 1) => "That partition has".to_owned(),
                (all, total) if all == total => format!("All {total} of those partitions have"),
                (some, _) => format!("{some} of those partitions have"),
            }
        ));
    }

    out.push(Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: if worst >= retention.saturating_mul(OVERSHOOT_ACT_TIMES) {
            Severity::Act
        } else {
            Severity::Consider
        },
        target: Target::TopicConfig,
        title: format!(
            "Records outlive `retention.ms`: the oldest is {} old against a limit of {}",
            human_ms(worst),
            human_ms(retention)
        ),
        detail,
        change,
        evidence,
        partitions: past.iter().map(|(partition, _, _)| *partition).collect(),
        from_analysis: false,
    }));
}

/// Whether anything bounds the bytes this topic can hold.
///
/// Time retention bounds age, not size: the disk a topic takes is whatever
/// its producers send inside one window. A byte cap is the bound, and the
/// value comes from the two things already known — the window and the flow.
fn byte_cap(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::ByteCap;
    let Some((deletes, _)) = policy(facts.entries) else {
        out.push(not_reported(check, key::CLEANUP_POLICY));
        return;
    };
    // A topic that only compacts is bounded by its keys, not by a limit.
    if !deletes {
        return;
    }
    for name in [key::RETENTION_BYTES, key::RETENTION_MS] {
        if entry(facts.entries, name).is_none() {
            out.push(not_reported(check, name));
            return;
        }
    }

    match (measured.retention_ms, measured.retention_bytes) {
        (None, None) => out.push(nothing_deletes(facts, measured)),
        (Some(retention), None) => out.push(no_cap(facts, measured, retention)),
        (retention, Some(cap)) => out.push(cap_against_time(facts, measured, retention, cap)),
    }
}

fn nothing_deletes(facts: &Facts<'_>, measured: &Measured) -> Outcome {
    let check = Check::ByteCap;
    let mut evidence = Vec::new();
    if let Some(bytes) = measured.bytes {
        evidence.push(Evidence::new("on disk, one copy", human_bytes(bytes)));
    }
    if let Some(per_day) = measured.bytes_per_day.filter(|found| *found > 0) {
        evidence.push(Evidence::new(
            "growth",
            format!("about {} a day", human_bytes(per_day)),
        ));
    }
    for name in [key::RETENTION_MS, key::RETENTION_BYTES] {
        if let Some(found) = text(facts.entries, name) {
            evidence.push(Evidence::new(&format!("`{name}`"), found));
        }
    }
    Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::TopicConfig,
        title: "Nothing is ever deleted from this topic: no time limit and no size limit"
            .to_owned(),
        detail: "`cleanup.policy` is `delete`, and neither `retention.ms` nor `retention.bytes` \
                 is a limit, so the topic grows until the disk is full. That is right for a log \
                 somebody replays from its beginning. It is also what a topic looks like when a \
                 limit was meant to be set and was not."
            .to_owned(),
        change: None,
        evidence,
        partitions: Vec::new(),
        from_analysis: false,
    })
}

/// The cap for a partition that settles at `window` bytes.
fn cap_for(window: i64, segment: Option<i64>) -> i64 {
    let wanted = window.saturating_mul(CAP_WINDOWS);
    match segment {
        Some(segment) => round_up_to_multiple(
            wanted.max(segment.saturating_mul(CAP_MIN_SEGMENTS)),
            segment,
        ),
        None => round_up_to_multiple(wanted.max(MIB), MIB),
    }
}

/// What a capped topic can hold at most, every partition and replica counted.
fn worst_case(cap: i64, segment: Option<i64>, measured: &Measured) -> i64 {
    let copies = i64::try_from(measured.partitions.max(1))
        .unwrap_or(i64::MAX)
        .saturating_mul(i64::try_from(measured.replication_factor.max(1)).unwrap_or(i64::MAX));
    cap.saturating_add(segment.unwrap_or(0))
        .saturating_mul(copies)
}

fn no_cap(facts: &Facts<'_>, measured: &Measured, retention: i64) -> Outcome {
    let check = Check::ByteCap;
    let segment = limit(number(facts.entries, key::SEGMENT_BYTES));
    let title = "Nothing bounds the disk this topic can use: records are deleted by age only";
    let lead = format!(
        "`retention.ms` deletes by age, so the disk this topic takes is whatever its producers \
         send in {}, and a producer that misbehaves has no ceiling.",
        human_ms(retention)
    );

    let Some((partition, window)) = measured
        .largest_window(retention)
        .filter(|(_, window)| *window > 0)
    else {
        return Outcome::Found(Finding {
            check,
            category: check.category(),
            severity: Severity::Consider,
            target: Target::TopicConfig,
            title: title.to_owned(),
            detail: format!(
                "{lead} `retention.bytes` is that ceiling, per partition. No value is offered \
                 here: the topic holds nothing to measure a flow from yet."
            ),
            change: None,
            evidence: vec![Evidence::new(
                "`retention.bytes`",
                current(facts.entries, key::RETENTION_BYTES, human_bytes).unwrap_or_default(),
            )],
            partitions: Vec::new(),
            from_analysis: false,
        });
    };

    let cap = cap_for(window, segment);
    let worst = worst_case(cap, segment, measured);
    let history = partition.span_ms();
    // Whether the segment size decided the cap rather than the flow: a cap
    // below two segments cannot act, so a slow topic behind large segments
    // gets a cap far above what it carries, and should be told why.
    let by_segments = segment.filter(|segment| {
        window.saturating_mul(CAP_WINDOWS) < segment.saturating_mul(CAP_MIN_SEGMENTS)
    });
    let mut evidence = vec![Evidence::new(
        "busiest partition",
        match partition.bytes_per_sec.and_then(to_i64) {
            Some(rate) => format!("partition {}, {}/s", partition.partition, human_bytes(rate)),
            None => format!("partition {}", partition.partition),
        },
    )];
    evidence.push(Evidence::new(
        &format!("one {} window of it", human_ms(retention)),
        human_bytes(window),
    ));
    evidence.push(Evidence::new(
        "cap",
        match by_segments {
            Some(segment) => format!(
                "{CAP_MIN_SEGMENTS} segments of {}, the least a cap can act on",
                human_bytes(segment)
            ),
            None => format!("{CAP_WINDOWS} windows, in whole segments"),
        },
    ));
    evidence.push(Evidence::new("worst case, whole topic", human_bytes(worst)));
    if let Some(history) = history {
        evidence.push(Evidence::new("history measured", human_ms(history)));
    }

    let mut detail = format!(
        "{lead} `retention.bytes` is that ceiling, per partition. At {} it deletes nothing \
         `retention.ms` would have kept, and it bounds the topic at {}: the cap plus one open \
         segment, for {} and {}.",
        match by_segments {
            Some(_) => format!("{CAP_MIN_SEGMENTS} segments"),
            None => format!("{CAP_WINDOWS} normal windows"),
        },
        human_bytes(worst),
        plural(measured.partitions, "partition"),
        plural(measured.replication_factor.max(1), "replica"),
    );
    if by_segments.is_some() {
        detail.push_str(&format!(
            " A window here is only {}; a smaller `segment.bytes` would let the cap sit closer \
             to it.",
            human_bytes(window)
        ));
    }
    if history.is_some_and(|history| history < retention) {
        detail.push_str(
            " The flow rests on less than one full window of history, so look again once the \
             topic is older than its retention.",
        );
    }

    Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::TopicConfig,
        title: title.to_owned(),
        detail,
        change: Some(Change {
            setting: key::RETENTION_BYTES.to_owned(),
            current: current(facts.entries, key::RETENTION_BYTES, human_bytes),
            recommended: format!("{} per partition", human_bytes(cap)),
            value: Some(cap.to_string()),
        }),
        evidence,
        partitions: Vec::new(),
        from_analysis: false,
    })
}

/// A cap is set: which of the two limits is the one that deletes.
fn cap_against_time(
    facts: &Facts<'_>,
    measured: &Measured,
    retention: Option<i64>,
    cap: i64,
) -> Outcome {
    let check = Check::ByteCap;
    let held = measured.busiest_flow().and_then(|flow| fill_ms(cap, flow));
    let (Some(retention), Some(held)) = (retention, held) else {
        return Outcome::Passed(
            check,
            match held {
                Some(held) => format!(
                    "a cap of {} per partition holds about {} at the measured flow",
                    human_bytes(cap),
                    human_ms(held)
                ),
                None => format!(
                    "a cap of {} per partition is set; no flow was measured to weigh it against",
                    human_bytes(cap)
                ),
            },
        );
    };
    if held >= retention {
        return Outcome::Passed(
            check,
            format!(
                "a cap of {} per partition holds about {} at the measured flow, so \
                 `retention.ms` ({}) deletes first",
                human_bytes(cap),
                human_ms(held),
                human_ms(retention)
            ),
        );
    }

    let segment = limit(number(facts.entries, key::SEGMENT_BYTES));
    let wanted = measured
        .largest_window(retention)
        .map(|(_, window)| cap_for(window, segment))
        .filter(|wanted| *wanted > cap);
    Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::TopicConfig,
        title: format!(
            "The byte cap deletes before `retention.ms` does: it keeps about {} of the {} asked \
             for",
            human_ms(held),
            human_ms(retention)
        ),
        detail: format!(
            "Both limits apply and whichever is reached first deletes. At the measured flow the \
             busiest partition passes `retention.bytes` after about {}, so that is the retention \
             a consumer gets. If {} is the promise, the cap has to hold more than one window of \
             flow. If the cap is the promise, `retention.ms` is documentation.",
            human_ms(held),
            human_ms(retention)
        ),
        change: wanted.map(|wanted| Change {
            setting: key::RETENTION_BYTES.to_owned(),
            current: current(facts.entries, key::RETENTION_BYTES, human_bytes),
            recommended: format!("{} per partition", human_bytes(wanted)),
            value: Some(wanted.to_string()),
        }),
        evidence: vec![
            Evidence::new("`retention.bytes`", human_bytes(cap)),
            Evidence::new("holds, at the measured flow", human_ms(held)),
            Evidence::new("`retention.ms`", human_ms(retention)),
        ],
        partitions: Vec::new(),
        from_analysis: false,
    })
}

/// A cap no larger than one segment lets a partition hold twice the cap.
fn cap_below_segment(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::CapBelowSegment;
    let Some(cap) = measured.retention_bytes else {
        return;
    };
    if !policy(facts.entries).is_some_and(|(deletes, _)| deletes) {
        return;
    }
    let Some(segment) = limit(number(facts.entries, key::SEGMENT_BYTES)) else {
        out.push(not_reported(check, key::SEGMENT_BYTES));
        return;
    };
    if segment < cap {
        out.push(Outcome::Passed(
            check,
            format!(
                "the cap ({}) is {} segments of {}",
                human_bytes(cap),
                cap / segment,
                human_bytes(segment)
            ),
        ));
        return;
    }

    let smaller = round_to_power_of_two(cap / 4, MIB);
    out.push(Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::TopicConfig,
        title: format!(
            "A partition can hold {} against a byte cap of {}: the cap is no larger than one \
             segment",
            human_bytes(cap.saturating_add(segment)),
            human_bytes(cap)
        ),
        detail: format!(
            "Only closed segments are deleted, so a partition holds up to the cap plus one open \
             segment. With `segment.bytes` as large as the cap that is at least twice what \
             `retention.bytes` says. A segment a quarter of the cap keeps the worst case at {}.",
            human_bytes(cap.saturating_add(smaller))
        ),
        change: (smaller < segment).then(|| Change {
            setting: key::SEGMENT_BYTES.to_owned(),
            current: current(facts.entries, key::SEGMENT_BYTES, human_bytes),
            recommended: human_bytes(smaller),
            value: Some(smaller.to_string()),
        }),
        evidence: vec![
            Evidence::new("`retention.bytes`", human_bytes(cap)),
            Evidence::new(
                "`segment.bytes`",
                current(facts.entries, key::SEGMENT_BYTES, human_bytes).unwrap_or_default(),
            ),
            Evidence::new(
                "worst case, one partition",
                human_bytes(cap.saturating_add(segment)),
            ),
        ],
        partitions: Vec::new(),
        from_analysis: false,
    }));
}

/// Whether a broker can be lost without losing records or writes.
fn replication(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::Replication;
    if measured.brokers <= 1 {
        out.push(Outcome::Skipped(
            check,
            "the cluster has one broker, so there is nowhere to put a second copy".to_owned(),
        ));
        return;
    }
    let replicas = measured.replication_factor;
    if replicas == 0 {
        out.push(Outcome::Skipped(
            check,
            "metadata carried no replica assignment".to_owned(),
        ));
        return;
    }
    let found = |title: String, detail: &str, severity, target, change, evidence| {
        Outcome::Found(Finding {
            check,
            category: check.category(),
            severity,
            target,
            title,
            detail: detail.to_owned(),
            change: Some(change),
            evidence,
            partitions: Vec::new(),
            from_analysis: false,
        })
    };
    let before = out.len();
    let min_isr = number(facts.entries, key::MIN_INSYNC_REPLICAS);
    let replicas_wide = i64::try_from(replicas).unwrap_or(i64::MAX);

    if replicas == 1 {
        out.push(found(
            "One copy of every record: losing a broker loses what it leads".to_owned(),
            "Each partition lives on a single broker. That broker's disk is the only copy, and \
             while it is down the partition is unavailable. Raising the count is a partition \
             reassignment, not a topic setting, and it copies the data while the topic is live.",
            Severity::Act,
            Target::Cluster,
            Change {
                setting: "replication factor".to_owned(),
                current: Some("1".to_owned()),
                recommended: measured.brokers.min(3).to_string(),
                value: None,
            },
            vec![
                Evidence::new("replicas", "1"),
                Evidence::new("brokers", measured.brokers.to_string()),
            ],
        ));
    }
    if let Some(min) = min_isr {
        let isr_evidence = vec![
            Evidence::new("replicas", replicas.to_string()),
            Evidence::new(
                "`min.insync.replicas`",
                current(facts.entries, key::MIN_INSYNC_REPLICAS, |found| {
                    found.to_string()
                })
                .unwrap_or_default(),
            ),
        ];
        if replicas >= 2 && min >= replicas_wide {
            out.push(found(
                format!(
                    "`min.insync.replicas` ({min}) equals the replica count: one broker \
                     restarting stops `acks=all` producers"
                ),
                "A producer using `acks=all` is refused while fewer than `min.insync.replicas` \
                 replicas are in sync. With the minimum equal to the replica count, every broker \
                 restart is an outage for those producers. One less keeps a second copy \
                 guaranteed and a restart survivable.",
                Severity::Consider,
                Target::TopicConfig,
                Change {
                    setting: key::MIN_INSYNC_REPLICAS.to_owned(),
                    current: current(facts.entries, key::MIN_INSYNC_REPLICAS, |found| {
                        found.to_string()
                    }),
                    recommended: (replicas_wide - 1).to_string(),
                    value: Some((replicas_wide - 1).to_string()),
                },
                isr_evidence,
            ));
        } else if replicas >= 3 && min == 1 {
            out.push(found(
                format!(
                    "`acks=all` is satisfied by a single replica: `min.insync.replicas` is 1 \
                     with {replicas} replicas"
                ),
                "A producer using `acks=all` is told a record is safe once every in-sync replica \
                 has it, and the in-sync set may shrink to the leader alone. A minimum of two \
                 means an acknowledged record is always on two brokers.",
                Severity::Consider,
                Target::TopicConfig,
                Change {
                    setting: key::MIN_INSYNC_REPLICAS.to_owned(),
                    current: current(facts.entries, key::MIN_INSYNC_REPLICAS, |found| {
                        found.to_string()
                    }),
                    recommended: "2".to_owned(),
                    value: Some("2".to_owned()),
                },
                isr_evidence,
            ));
        }
    }
    if text(facts.entries, key::UNCLEAN_LEADER_ELECTION) == Some("true") {
        out.push(found(
            "Unclean leader election is on: an out-of-date replica may take over and drop \
             acknowledged records"
                .to_owned(),
            "When every in-sync replica is gone, this setting lets a replica that was behind \
             become leader. The partition comes back sooner, and whatever that replica had not \
             copied is lost without an error to anyone.",
            Severity::Consider,
            Target::TopicConfig,
            Change {
                setting: key::UNCLEAN_LEADER_ELECTION.to_owned(),
                current: current(facts.entries, key::UNCLEAN_LEADER_ELECTION, |found| {
                    found.to_string()
                }),
                recommended: "false".to_owned(),
                value: Some("false".to_owned()),
            },
            vec![Evidence::new("replicas", replicas.to_string())],
        ));
    }

    if out.len() == before {
        out.push(Outcome::Passed(
            check,
            match min_isr {
                Some(min) => format!("{replicas} replicas, `min.insync.replicas` {min}"),
                None => format!(
                    "{replicas} replicas; this broker does not report `min.insync.replicas`"
                ),
            },
        ));
    }
}

/// Whether records are stamped ahead of the clock.
fn future_timestamps(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::FutureTimestamps;
    let ahead_of = |stamp: i64| stamp.saturating_sub(facts.now_ms);
    let ends = measured
        .per_partition
        .iter()
        .filter_map(|partition| partition.newest_ms)
        .max();
    // A scan read every record, so it sees a stamp in the middle of the log
    // that the two ends cannot.
    let scanned = facts.scan.and_then(|scan| scan.total_stats.max_timestamp);
    let Some(newest) = ends.into_iter().chain(scanned).max() else {
        if measured.records != Some(0) {
            out.push(Outcome::Skipped(
                check,
                "no record timestamps were read".to_owned(),
            ));
        }
        return;
    };
    let ahead = ahead_of(newest);
    if ahead <= FUTURE_TOLERANCE_MS {
        out.push(Outcome::Passed(
            check,
            "no record is stamped ahead of the clock".to_owned(),
        ));
        return;
    }

    let clock = text(facts.entries, key::MESSAGE_TIMESTAMP_TYPE);
    let mut evidence = vec![Evidence::new("furthest ahead", human_ms(ahead))];
    if let Some(clock) = clock {
        evidence.push(Evidence::new("`message.timestamp.type`", clock));
    }
    out.push(Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::TopicConfig,
        title: format!(
            "Records are stamped up to {} ahead of the clock",
            human_ms(ahead)
        ),
        detail: "Time retention counts from a record's timestamp, so a record stamped ahead is \
                 kept that much longer than `retention.ms`, and its whole segment is kept with \
                 it. The stamp is the producer's clock. `LogAppendTime` has the broker stamp \
                 records on arrival, at the price of the producers' own event times."
            .to_owned(),
        change: (clock == Some("CreateTime")).then(|| Change {
            setting: key::MESSAGE_TIMESTAMP_TYPE.to_owned(),
            current: current(facts.entries, key::MESSAGE_TIMESTAMP_TYPE, |found| {
                found.to_string()
            }),
            recommended: "LogAppendTime".to_owned(),
            value: Some("LogAppendTime".to_owned()),
        }),
        evidence,
        partitions: measured
            .per_partition
            .iter()
            .filter(|partition| {
                partition
                    .newest_ms
                    .is_some_and(|stamp| ahead_of(stamp) > FUTURE_TOLERANCE_MS)
            })
            .map(|partition| partition.partition)
            .collect(),
        // Only a scan sees a stamp in the middle of the log.
        from_analysis: scanned.is_some_and(|stamp| ends.is_none_or(|end| stamp > end)),
    }));
}

/// Whether compaction is keeping up with overwrites.
///
/// Measured on what is retained: distinct keys against keyed records. Needs
/// the analysis, because nothing short of reading the keys can count them.
fn compaction(facts: &Facts<'_>, out: &mut Vec<Outcome>) {
    let check = Check::Compaction;
    if !policy(facts.entries).is_some_and(|(_, compacts)| compacts) {
        return;
    }
    let scan = match usable_scan(facts, "counts distinct keys") {
        Ok((scan, _)) => scan,
        Err(reason) => {
            out.push(Outcome::Skipped(check, reason));
            return;
        }
    };
    let totals = &scan.total_stats;
    let keyed = totals.total_msgs.saturating_sub(totals.null_keys);
    if keyed < MIN_RECORDS_TO_JUDGE {
        out.push(Outcome::Skipped(
            check,
            format!("too few keyed records to judge: {}", grouped(keyed)),
        ));
        return;
    }
    // The sketch can read a little above the true count.
    let distinct = totals.approx_uniq_keys.min(keyed);
    let superseded = keyed - distinct;
    let share = percent(to_f64(superseded) / to_f64(keyed));
    if superseded.saturating_mul(2) < keyed {
        out.push(Outcome::Passed(
            check,
            format!("about {share} of the retained records are superseded copies"),
        ));
        return;
    }

    let mut evidence = vec![
        Evidence::new("records with a key", grouped(keyed)),
        Evidence::new("distinct keys, estimated", grouped(distinct)),
    ];
    for name in [key::MIN_CLEANABLE_DIRTY_RATIO, key::MAX_COMPACTION_LAG_MS] {
        if let Some(found) = text(facts.entries, name) {
            evidence.push(Evidence::new(&format!("`{name}`"), found));
        }
    }
    out.push(Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::TopicConfig,
        title: format!(
            "About {share} of the retained records are superseded copies of a newer record \
             with the same key"
        ),
        detail: "Compaction keeps the newest record per key, and here it has not caught up: a \
                 consumer reading from the start, and anything rebuilding state from this topic, \
                 reads every copy. Two settings bring it forward. A lower \
                 `min.cleanable.dirty.ratio` starts cleaning sooner, and `max.compaction.lag.ms` \
                 puts a deadline on it. Both cost cleaner I/O. Distinct keys are a sketch \
                 estimate, good to about two percent."
            .to_owned(),
        change: None,
        evidence,
        partitions: Vec::new(),
        from_analysis: true,
    }));
}

// ---------------------------------------------------------------------------
// Performance
// ---------------------------------------------------------------------------

/// Whether writes use the partitions the topic has.
fn partition_spread(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::PartitionSpread;
    if measured.partitions < 2 {
        return;
    }
    let Some(spread) = measured.spread() else {
        if measured.bytes.is_none() {
            out.push(Outcome::Skipped(
                check,
                "partition sizes were not read".to_owned(),
            ));
        }
        return;
    };
    if spread.total < MIN_BYTES_TO_JUDGE {
        out.push(Outcome::Skipped(
            check,
            format!("too little data to judge: {}", human_bytes(spread.total)),
        ));
        return;
    }
    let partitions = measured.partitions;
    // "went to" for writes and "sit on" for what is retained: the second is
    // a statement about the past, and saying it as the first would claim a
    // producer is doing something it may have stopped doing.
    let sentence = |verb_recent: &str, verb_retained: &str| {
        if spread.recent {
            format!(
                "The last 24 h of writes {verb_recent} {} of {partitions} partitions",
                spread.in_use
            )
        } else {
            format!(
                "The retained records {verb_retained} {} of {partitions} partitions",
                spread.in_use
            )
        }
    };
    // Concentrated when the writes amount to half the partitions or fewer.
    // Halved on the right rather than doubled on the left: the invariant
    // grep reads a float literal starting with that digit as a release.
    let concentrated =
        spread.effective <= to_f64(u64::try_from(partitions).unwrap_or(u64::MAX)) * 0.5;
    if !concentrated {
        out.push(Outcome::Passed(
            check,
            sentence("are spread over", "are spread over").replacen('T', "t", 1),
        ));
        return;
    }

    let amount = |partition: &super::PartitionMeasure| {
        if spread.recent {
            partition.recent_bytes.unwrap_or(0)
        } else {
            partition.bytes.unwrap_or(0)
        }
    };
    let busiest = measured
        .per_partition
        .iter()
        .max_by_key(|partition| amount(partition));
    let mut evidence = Vec::new();
    if let Some(busiest) = busiest {
        evidence.push(Evidence::new(
            "busiest partition",
            format!(
                "partition {}, {} of {}",
                busiest.partition,
                percent(i64_to_f64(amount(busiest)) / i64_to_f64(spread.total)),
                human_bytes(spread.total)
            ),
        ));
    }
    evidence.push(Evidence::new(
        "evenly loaded equivalent",
        format!("{:.1} of {partitions} partitions", spread.effective),
    ));

    let keyed = facts.scan.map(|scan| {
        let totals = &scan.total_stats;
        (
            totals.total_msgs.saturating_sub(totals.null_keys),
            totals.total_msgs,
        )
    });
    let cause = match keyed {
        Some((0, _)) => "No record carried a key, so the producer's partitioner chose. A \
                         producer that spreads keyless records over the partitions uses all of \
                         them."
            .to_owned(),
        Some((keyed, total)) if total > 0 => format!(
            "{} of records carry a key and the key decides the partition, so this is how the \
             keys are distributed. More partitions do not spread a hot key; a different key, or \
             a salt on it, does.",
            percent(to_f64(keyed) / to_f64(total))
        ),
        _ => "Whether the fix is the producer's partitioner or the key depends on whether \
              records carry keys, which the analysis measures."
            .to_owned(),
    };
    evidence.push(Evidence::new(
        "records with a key",
        match keyed {
            Some((keyed, total)) if total > 0 => percent(to_f64(keyed) / to_f64(total)),
            _ => "not measured".to_owned(),
        },
    ));

    out.push(Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::Producer,
        title: sentence("went to", "sit on"),
        detail: format!(
            "Work that sits on one partition is handled by one leader and, in a consumer group, \
             by one member; the other partitions add nothing to throughput. {cause}"
        ),
        change: None,
        evidence,
        partitions: measured
            .per_partition
            .iter()
            .filter(|partition| amount(partition).saturating_mul(100) >= spread.total)
            .map(|partition| partition.partition)
            .collect(),
        // With a scan this says whether records carry keys, which is the
        // half of the finding that names the fix.
        from_analysis: keyed.is_some(),
    }));
}

/// Whether leadership is spread over the brokers.
fn leader_spread(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::LeaderSpread;
    if measured.partitions < 2 {
        return;
    }
    if measured.brokers <= 1 {
        out.push(Outcome::Skipped(
            check,
            "the cluster has one broker, so every partition is led by it".to_owned(),
        ));
        return;
    }
    let mut led: BTreeMap<i32, usize> = BTreeMap::new();
    let mut displaced = Vec::new();
    for partition in &facts.partitions {
        let Some(leader) = partition.leader else {
            continue;
        };
        *led.entry(leader).or_insert(0) += 1;
        if partition
            .replicas
            .first()
            .is_some_and(|preferred| *preferred != leader)
        {
            displaced.push(partition.partition);
        }
    }
    if led.is_empty() {
        out.push(Outcome::Skipped(
            check,
            "metadata named no leaders".to_owned(),
        ));
        return;
    }
    let evidence = vec![Evidence::new(
        "partitions led",
        led.iter()
            .map(|(broker, count)| format!("broker {broker}: {count}"))
            .collect::<Vec<_>>()
            .join(", "),
    )];
    let partitions = measured.partitions;

    if !displaced.is_empty() {
        out.push(Outcome::Found(Finding {
            check,
            category: check.category(),
            severity: Severity::Consider,
            target: Target::Cluster,
            title: format!(
                "{} of {partitions} partitions are not led by their preferred replica",
                displaced.len()
            ),
            detail: "Replica assignment spreads the preferred leaders over the brokers. After a \
                     broker restarts, leadership stays where it failed over to, and the brokers \
                     that picked it up carry the extra produce and fetch traffic. A preferred \
                     leader election moves it back and copies no data."
                .to_owned(),
            change: None,
            evidence,
            partitions: displaced,
            from_analysis: false,
        }));
        return;
    }
    if let (1, Some(broker)) = (led.len(), led.keys().next()) {
        out.push(Outcome::Found(Finding {
            check,
            category: check.category(),
            severity: Severity::Consider,
            target: Target::Cluster,
            title: format!("Broker {broker} leads all {partitions} partitions"),
            detail: format!(
                "Every produce and fetch for this topic goes through one broker of {}. The \
                 preferred replicas were assigned that way, so an election changes nothing: a \
                 reassignment that puts the first replica on different brokers does.",
                measured.brokers
            ),
            change: None,
            evidence,
            partitions: Vec::new(),
            from_analysis: false,
        }));
        return;
    }
    out.push(Outcome::Passed(
        check,
        format!(
            "leaders are on {} of {} brokers, each on its preferred replica",
            led.len(),
            measured.brokers
        ),
    ));
}

/// Whether segments roll at a sensible rate.
fn segment_roll(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::SegmentRoll;
    let Some(segment) = limit(number(facts.entries, key::SEGMENT_BYTES)) else {
        out.push(not_reported(check, key::SEGMENT_BYTES));
        return;
    };
    let Some(flow) = measured.busiest_flow() else {
        out.push(Outcome::Skipped(
            check,
            "no partition is being written to, so there is no flow to measure".to_owned(),
        ));
        return;
    };
    let Some(fill) = fill_ms(segment, flow) else {
        return;
    };
    let hourly = to_i64(flow * 3600.0)
        .map(|bytes| round_to_power_of_two(bytes, MIB).min(SEGMENT_CEILING))
        .filter(|wanted| *wanted > segment);
    let (true, Some(wanted)) = (fill < FAST_FILL_MS, hourly) else {
        out.push(Outcome::Passed(
            check,
            format!(
                "a segment of {} takes about {} to fill on the busiest partition",
                human_bytes(segment),
                human_ms(fill)
            ),
        ));
        return;
    };

    let per_day = DAY_MS / fill.max(1);
    out.push(Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::TopicConfig,
        title: format!(
            "A segment fills in {} on the busiest partition",
            human_ms(fill)
        ),
        detail: format!(
            "Every roll closes a file, builds its indexes and opens another, and every segment \
             is files a broker keeps open. At this flow that is about {per_day} segments a day \
             per partition. One that takes about an hour to fill is {}, and deletion still moves \
             in steps far smaller than `retention.ms`.",
            human_bytes(wanted)
        ),
        change: Some(Change {
            setting: key::SEGMENT_BYTES.to_owned(),
            current: current(facts.entries, key::SEGMENT_BYTES, human_bytes),
            recommended: human_bytes(wanted),
            value: Some(wanted.to_string()),
        }),
        evidence: vec![
            Evidence::new(
                "flow, busiest partition",
                format!(
                    "{}/s",
                    to_i64(flow).map_or_else(|| "?".to_owned(), human_bytes)
                ),
            ),
            Evidence::new("segments a day, per partition", per_day.to_string()),
        ],
        partitions: Vec::new(),
        from_analysis: false,
    }));
}

/// How much of the disk is payload.
///
/// The bytes a topic occupies against the key and value bytes it carries.
/// What is left is headers and batch framing, and on small records sent one
/// at a time it is most of the disk.
fn record_overhead(facts: &Facts<'_>, measured: &Measured, out: &mut Vec<Outcome>) {
    let check = Check::RecordOverhead;
    let (scan, share) = match usable_scan(facts, "measures payload bytes") {
        Ok(found) => found,
        Err(reason) => {
            out.push(Outcome::Skipped(check, reason));
            return;
        }
    };
    let totals = &scan.total_stats;
    let records = totals.total_msgs;
    if records < MIN_RECORDS_TO_JUDGE {
        out.push(Outcome::Skipped(
            check,
            format!("too few records to judge: {}", grouped(records)),
        ));
        return;
    }
    // The payload is what the scan read; the disk is the whole topic. They
    // are compared like for like, so a scan that stopped a little short is
    // weighed against the same share of the disk.
    let Some(disk) = measured
        .bytes
        .and_then(|bytes| to_i64(i64_to_f64(bytes) * share))
        .filter(|found| *found > 0)
    else {
        out.push(Outcome::Skipped(
            check,
            "partition sizes were not read".to_owned(),
        ));
        return;
    };
    let payload = totals
        .key_size
        .as_ref()
        .map_or(0, |size| size.sum)
        .saturating_add(totals.value_size.as_ref().map_or(0, |size| size.sum));
    let Some(payload) = i64::try_from(payload).ok().filter(|found| *found > 0) else {
        return;
    };
    let on_disk = percent(i64_to_f64(disk) / i64_to_f64(payload));
    let overhead = disk.saturating_sub(payload);
    if overhead.saturating_mul(2) < disk {
        out.push(Outcome::Passed(
            check,
            format!("bytes on disk are {on_disk} of the key and value bytes"),
        ));
        return;
    }

    let records_wide = i64::try_from(records).unwrap_or(i64::MAX).max(1);
    out.push(Outcome::Found(Finding {
        check,
        category: check.category(),
        severity: Severity::Consider,
        target: Target::Producer,
        title: format!(
            "{} of this topic's disk is not key or value: a record carries {} and occupies {}",
            percent(i64_to_f64(overhead) / i64_to_f64(disk)),
            human_bytes(nearest(payload, records_wide)),
            human_bytes(nearest(disk, records_wide))
        ),
        detail: "What is left is record headers and batch framing. Framing is paid per batch, \
                 so records sent one at a time each pay all of it. Batching at the producer \
                 (`linger.ms`, `batch.size`) shares it out, and compressing there \
                 (`compression.type` on the producer) shrinks the rest: less disk, less network \
                 and fewer requests for the same records. kaas-ui cannot see batch boundaries \
                 or codecs yet, so it cannot say how much each would save."
            .to_owned(),
        change: None,
        evidence: vec![
            Evidence::new(
                "on disk, per record",
                human_bytes(nearest(disk, records_wide)),
            ),
            Evidence::new(
                "key and value, per record",
                human_bytes(nearest(payload, records_wide)),
            ),
            Evidence::new("records", grouped(records)),
        ],
        partitions: Vec::new(),
        from_analysis: true,
    }));
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn not_reported(check: Check, name: &str) -> Outcome {
    Outcome::Skipped(check, format!("this broker does not report `{name}`"))
}

/// The analysis, when it read most of the topic, and the share it read.
///
/// "Most" rather than "all" because of how an analysis is started: its
/// record cap defaults to the topic's retained count as the page loaded, so
/// on a topic still being written to the scan stops a few records short of a
/// log end that moved, and reports itself as a sample. That is a scan of the
/// topic in every sense these checks care about. A real sample is not — it
/// describes the oldest records, and a ratio taken from it is a number about
/// a different thing.
fn usable_scan<'a>(
    facts: &Facts<'a>,
    because: &str,
) -> Result<(&'a crate::analysis::TopicAnalysis, f64), String> {
    let Some(scan) = facts.scan else {
        return Err(format!("needs the analysis, which {because}"));
    };
    if scan.complete {
        return Ok((scan, 1.0));
    }
    match scan.scanned_fraction {
        Some(share) if (SCAN_SHARE_TO_JUDGE..=1.0).contains(&share) => Ok((scan, share)),
        Some(share) => Err(format!(
            "needs an analysis of most of the topic; the last one read {}",
            percent(share)
        )),
        None => {
            Err("needs an analysis of most of the topic; the last one read a sample".to_owned())
        }
    }
}

/// How long `bytes` takes to arrive at `flow` bytes per second.
fn fill_ms(bytes: i64, flow: f64) -> Option<i64> {
    if flow <= 0.0 {
        return None;
    }
    to_i64(i64_to_f64(bytes) / flow * 1000.0)
}

/// The longest duration a person would type that is no longer than `ms`.
fn typable(ms: i64) -> i64 {
    TYPABLE_MS
        .iter()
        .copied()
        .filter(|step| *step <= ms)
        .max()
        .unwrap_or(MINUTE_MS)
}

/// `value ÷ by`, to the nearest whole rather than rounded down.
///
/// 96 bytes of payload that divide out as 95.99 should not print as 95.
fn nearest(value: i64, by: i64) -> i64 {
    if by <= 0 {
        return value;
    }
    value.saturating_add(by / 2) / by
}

fn percent(share: f64) -> String {
    format!("{:.0}%", share * 100.0)
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// A count with thousands separators.
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}
