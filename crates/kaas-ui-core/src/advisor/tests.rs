//! The advisor against fixtures, the first of which is a real topic.
//!
//! `canary()` is `kaas/kaas-canary-v1` as it stood on 2026-12-04: one record a
//! second, 268 bytes each on disk, written to one partition at a time, behind
//! a one-day `retention.ms` and a seven-day `segment.ms`. It is the topic the
//! profile advisor this module replaced got wrong three ways at once, so it is
//! the fixture the replacement is held to.

use super::*;
use crate::analysis::{AnalysisStats, AnalysisStop, SizeStats};

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const MIB: i64 = 1024 * 1024;
const GIB: i64 = 1024 * MIB;
const NOW: i64 = 1_796_428_100_000;

fn setting(name: &str, value: &str, explicit: bool) -> ConfigEntryDto {
    ConfigEntryDto {
        name: name.to_owned(),
        value: Some(value.to_owned()),
        source: "x".to_owned(),
        is_explicit: explicit,
        is_sensitive: false,
        read_only: false,
        documentation: None,
    }
}

/// A delete topic with a time limit, a segment size and the default roll.
fn deletes(retention_ms: i64, retention_bytes: i64, segment_bytes: i64) -> Vec<ConfigEntryDto> {
    vec![
        setting("cleanup.policy", "delete", false),
        setting("retention.ms", &retention_ms.to_string(), true),
        setting(
            "retention.bytes",
            &retention_bytes.to_string(),
            retention_bytes > 0,
        ),
        setting("segment.bytes", &segment_bytes.to_string(), true),
        setting("segment.ms", &(7 * DAY).to_string(), false),
        setting("message.timestamp.type", "CreateTime", false),
    ]
}

/// One partition on broker 0: `bytes` written evenly from `oldest_ago` to
/// `newest_ago` before now.
fn partition(
    index: i32,
    bytes: i64,
    records: i64,
    oldest_ago: i64,
    newest_ago: i64,
) -> PartitionFacts {
    PartitionFacts::new(index)
        .with_placement(Some(0), [0])
        .with_maybe_bytes(Some(bytes))
        .with_maybe_offsets(Some(1_000), Some(1_000 + records))
        .with_maybe_timestamps(Some(NOW - oldest_ago), Some(NOW - newest_ago))
}

fn empty(index: i32) -> PartitionFacts {
    PartitionFacts::new(index)
        .with_placement(Some(0), [0])
        .with_maybe_bytes(Some(0))
        .with_maybe_offsets(Some(0), Some(0))
}

fn canary_partitions() -> Vec<PartitionFacts> {
    vec![
        // Written for thirteen hours on the 23rd of November, nothing since.
        partition(
            0,
            12_351_316,
            46_087,
            11 * DAY + 21 * HOUR,
            11 * DAY + 8 * HOUR,
        ),
        // Where the canary is writing now, for the last day and a half.
        partition(1, 34_401_552, 128_386, 128_386 * SECOND, 5 * SECOND),
        // Two minutes of records from the 21st.
        partition(
            2,
            34_380,
            129,
            13 * DAY + 8 * HOUR,
            13 * DAY + 8 * HOUR - 2 * MINUTE,
        ),
    ]
}

fn canary_config() -> Vec<ConfigEntryDto> {
    deletes(DAY, -1, 16 * MIB)
}

fn advise(
    partitions: Vec<PartitionFacts>,
    entries: &[ConfigEntryDto],
    brokers: usize,
    scan: Option<&TopicAnalysis>,
) -> Advice {
    Advice::build(&Facts::new("orders", NOW, brokers, partitions, entries).with_maybe_scan(scan))
}

fn finding(advice: &Advice, check: Check) -> &Finding {
    advice
        .findings
        .iter()
        .find(|found| found.check == check)
        .unwrap_or_else(|| panic!("no {check:?} finding in {:?}", checks(advice)))
}

fn checks(advice: &Advice) -> Vec<Check> {
    advice.findings.iter().map(|found| found.check).collect()
}

fn passed(advice: &Advice, check: Check) -> &str {
    advice
        .passed
        .iter()
        .find(|found| found.check == check)
        .map(|found| found.note.as_str())
        .unwrap_or_else(|| panic!("{check:?} did not pass: {:?}", advice.findings))
}

fn skipped(advice: &Advice, check: Check) -> &str {
    advice
        .skipped
        .iter()
        .find(|found| found.check == check)
        .map(|found| found.reason.as_str())
        .unwrap_or_else(|| panic!("{check:?} was not skipped"))
}

fn silent(advice: &Advice, check: Check) -> bool {
    !checks(advice).contains(&check)
        && !advice.passed.iter().any(|found| found.check == check)
        && !advice.skipped.iter().any(|found| found.check == check)
}

fn stats(records: u64, null_keys: u64, distinct_keys: u64, payload: u64) -> AnalysisStats {
    AnalysisStats {
        partition: None,
        total_msgs: records,
        min_offset: Some(0),
        max_offset: Some(i64::try_from(records).unwrap()),
        min_timestamp: Some(NOW - DAY),
        max_timestamp: Some(NOW),
        missing_timestamps: 0,
        null_keys,
        null_values: 0,
        approx_uniq_keys: distinct_keys,
        approx_uniq_values: records,
        key_size: None,
        value_size: Some(SizeStats {
            sum: payload,
            min: 1,
            max: payload,
            avg: 1.0,
            p50: None,
            p75: None,
            p95: None,
            p99: None,
            p999: None,
        }),
        hourly_msg_counts: Vec::new(),
        hourly_truncated: false,
        malformed_batches: 0,
    }
}

fn scan(records: u64, null_keys: u64, distinct_keys: u64, payload: u64) -> TopicAnalysis {
    TopicAnalysis {
        started_at: NOW,
        finished_at: NOW,
        complete: true,
        stopped_by: AnalysisStop::End,
        scanned_fraction: Some(1.0),
        clock: Some("createTime".to_owned()),
        total_stats: stats(records, null_keys, distinct_keys, payload),
        partition_stats: Vec::new(),
        errors: Vec::new(),
        advice: None,
    }
}

// ---------------------------------------------------------------------------
// The canary
// ---------------------------------------------------------------------------

#[test]
fn the_canary_gets_three_findings_and_no_more() {
    let advice = advise(canary_partitions(), &canary_config(), 1, None);
    assert_eq!(
        checks(&advice),
        [Check::RetentionMet, Check::ByteCap, Check::PartitionSpread],
        "worst first, and nothing a single broker cannot act on"
    );
}

#[test]
fn records_that_outlive_their_retention_are_named_with_their_age() {
    let advice = advise(canary_partitions(), &canary_config(), 1, None);
    let found = finding(&advice, Check::RetentionMet);

    assert_eq!(found.severity, Severity::Act, "thirteen days against one");
    assert!(found.title.contains("13.3 d"), "{}", found.title);
    assert!(found.title.contains("limit of 1 d"), "{}", found.title);
    // Every partition: the live one too, whose oldest record is a day and a
    // half old because a sixteen-megabyte segment takes seventeen hours to
    // fill at this flow.
    assert_eq!(found.partitions, [0, 1, 2]);

    let change = found.change.as_ref().expect("a roll to recommend");
    assert_eq!(change.setting, "segment.ms");
    assert_eq!(change.current.as_deref(), Some("7 d (default)"));
    assert_eq!(
        change.recommended, "2 h",
        "a tenth of a day, as a person types it"
    );
    assert_eq!(change.value.as_deref(), Some("7200000"));
}

#[test]
fn a_quiet_partition_holding_expired_records_is_said_as_measured() {
    // The sentence the profile advisor got backwards: it told this topic a
    // quiet partition needs no roll because the broker deletes its last
    // segment. This one states what the partitions show and names no broker.
    let advice = advise(canary_partitions(), &canary_config(), 1, None);
    let detail = &finding(&advice, Check::RetentionMet).detail;
    assert!(
        detail.contains("2 of those partitions have received nothing for longer than the limit"),
        "{detail}"
    );
    assert!(!detail.to_lowercase().contains("apache"), "{detail}");
}

#[test]
fn a_byte_cap_is_two_windows_of_the_busiest_partition_in_whole_segments() {
    let advice = advise(canary_partitions(), &canary_config(), 1, None);
    let found = finding(&advice, Check::ByteCap);
    let change = found.change.as_ref().expect("a cap to recommend");

    // 268 B/s for a day is 22 MiB; twice that, rounded up to 16 MiB segments.
    assert_eq!(change.setting, "retention.bytes");
    assert_eq!(change.current.as_deref(), Some("unlimited (default)"));
    assert_eq!(change.recommended, "48 MiB per partition");
    assert_eq!(change.value.as_deref(), Some("50331648"));
    // The cap plus one open segment, on three partitions with one replica.
    assert!(found.detail.contains("192 MiB"), "{}", found.detail);
    assert_eq!(found.severity, Severity::Consider, "nothing is failing");
}

#[test]
fn flow_is_not_diluted_by_what_retention_deleted_from_the_middle() {
    // First record to last spans thirteen days; the topic was written for two
    // of them. Dividing by thirteen is the sixth-of-the-truth the old advisor
    // reported. One record a second at 268 bytes is 23 MB a day.
    let advice = advise(canary_partitions(), &canary_config(), 1, None);
    let per_day = advice.measured.bytes_per_day.expect("measured");
    assert!((22_900_000..23_400_000).contains(&per_day), "{per_day}");
    let records = advice.measured.records_per_day.expect("measured");
    assert!((86_000..86_800).contains(&records), "{records}");
}

#[test]
fn writes_on_one_partition_of_three_are_a_performance_finding() {
    let advice = advise(canary_partitions(), &canary_config(), 1, None);
    let found = finding(&advice, Check::PartitionSpread);
    assert_eq!(found.category, Category::Performance);
    assert_eq!(
        found.title,
        "The last 24 h of writes went to 1 of 3 partitions"
    );
    assert_eq!(found.partitions, [1]);
    assert_eq!(advice.measured.partitions_in_use, Some(1));
    assert!(advice.measured.in_use_is_recent);
    assert!(
        found.detail.contains("the analysis measures"),
        "{}",
        found.detail
    );
}

#[test]
fn the_cause_of_a_skew_is_the_partitioner_or_the_key_by_what_the_scan_saw() {
    let keyless = scan(174_602, 174_602, 0, 16_761_600);
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&keyless));
    let detail = &finding(&advice, Check::PartitionSpread).detail;
    assert!(detail.contains("No record carried a key"), "{detail}");

    let keyed = scan(174_602, 0, 9_000, 16_761_600);
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&keyed));
    let detail = &finding(&advice, Check::PartitionSpread).detail;
    assert!(detail.contains("100% of records carry a key"), "{detail}");
    assert!(detail.contains("do not spread a hot key"), "{detail}");
}

#[test]
fn the_canary_on_one_broker_skips_what_one_broker_cannot_do() {
    let advice = advise(canary_partitions(), &canary_config(), 1, None);
    assert!(skipped(&advice, Check::Replication).contains("one broker"));
    assert!(skipped(&advice, Check::LeaderSpread).contains("one broker"));
    assert!(skipped(&advice, Check::RecordOverhead).contains("needs the analysis"));
    assert!(passed(&advice, Check::SegmentRoll).contains("17.3 h"));
    assert!(passed(&advice, Check::FutureTimestamps).contains("ahead of the clock"));
    // Not compacted and no cap set: those two have nothing to say.
    assert!(silent(&advice, Check::Compaction));
    assert!(silent(&advice, Check::CapBelowSegment));
}

// ---------------------------------------------------------------------------
// Flow
// ---------------------------------------------------------------------------

#[test]
fn a_burst_on_a_quiet_partition_is_never_projected_across_a_window() {
    // Ten megabytes in two minutes, a week ago. Multiplied out that is seven
    // gigabytes a day; what the partition actually settles at is what it
    // holds.
    let burst = partition(0, 10 * MIB, 5_000, 7 * DAY, 7 * DAY - 2 * MINUTE);
    let advice = advise(vec![burst], &deletes(30 * DAY, -1, MIB), 1, None);
    let change = finding(&advice, Check::ByteCap)
        .change
        .clone()
        .expect("a cap");
    assert_eq!(change.recommended, "20 MiB per partition");
}

#[test]
fn a_slow_topic_behind_large_segments_is_told_the_segment_sets_its_cap() {
    // `kaas/kperf`, live: three megabytes a partition behind 1 GiB segments.
    // The flow wants a cap of megabytes; two segments is the least that acts.
    let slow = partition(0, 3 * MIB, 3_000, 46 * DAY, 46 * DAY - HOUR);
    let advice = advise(vec![slow], &deletes(7 * DAY, -1, GIB), 1, None);
    let found = finding(&advice, Check::ByteCap);
    assert_eq!(
        found
            .change
            .as_ref()
            .map(|change| change.recommended.as_str()),
        Some("2 GiB per partition")
    );
    assert!(
        found.detail.contains("A window here is only 3 MiB"),
        "{}",
        found.detail
    );
    assert!(
        found
            .evidence
            .iter()
            .any(|row| row.value.contains("the least a cap can act on")),
        "{:?}",
        found.evidence
    );
}

#[test]
fn a_topic_younger_than_its_retention_is_projected_and_says_so() {
    // One hour old, a megabyte a second, seven days of retention. What is on
    // disk is an hour's worth; the cap has to hold a week's.
    let young = partition(0, 3_600 * MIB, 3_600_000, HOUR, SECOND);
    let advice = advise(vec![young], &deletes(7 * DAY, -1, GIB), 1, None);
    let found = finding(&advice, Check::ByteCap);
    let cap: i64 = found
        .change
        .as_ref()
        .and_then(|change| change.value.as_deref())
        .and_then(|value| value.parse().ok())
        .expect("a cap");
    // Two weeks of a megabyte a second, give or take the rounding to a GiB.
    let two_weeks = 14 * 86_400 * MIB;
    assert!((two_weeks..two_weeks + 2 * GIB).contains(&cap), "{cap}");
    assert!(
        found.detail.contains("less than one full window"),
        "{}",
        found.detail
    );
}

#[test]
fn a_span_shorter_than_a_minute_is_not_a_rate() {
    let batch = partition(0, MIB, 1_000, 30 * SECOND, SECOND);
    let advice = advise(vec![batch], &deletes(DAY, -1, MIB), 1, None);
    assert_eq!(advice.measured.per_partition[0].bytes_per_sec, None);
    assert!(skipped(&advice, Check::SegmentRoll).contains("no flow"));
}

#[test]
fn nothing_measured_is_absent_not_zero() {
    let unmeasured = vec![PartitionFacts::new(0), PartitionFacts::new(1)];
    let advice = advise(unmeasured, &canary_config(), 1, None);
    assert_eq!(advice.measured.bytes, None);
    assert_eq!(advice.measured.records, None);
    assert_eq!(advice.measured.bytes_per_day, None);
    assert_eq!(advice.measured.oldest_age_ms, None);
    assert_eq!(advice.measured.partitions_in_use, None);
    assert!(skipped(&advice, Check::RetentionMet).contains("no record timestamps"));
    assert!(skipped(&advice, Check::PartitionSpread).contains("sizes were not read"));
}

// ---------------------------------------------------------------------------
// Retention
// ---------------------------------------------------------------------------

#[test]
fn a_record_a_little_past_its_limit_is_the_segment_grain_and_passes() {
    let healthy = partition(0, 64 * MIB, 100_000, DAY + 2 * HOUR, SECOND);
    let advice = advise(vec![healthy], &deletes(DAY, -1, MIB), 1, None);
    assert!(passed(&advice, Check::RetentionMet).contains("against a limit of 1 d"));
}

#[test]
fn an_overshoot_under_twice_the_limit_is_to_consider_not_to_act_on() {
    let slow = partition(0, 8 * MIB, 100_000, DAY + 12 * HOUR, SECOND);
    let advice = advise(vec![slow], &deletes(DAY, -1, 16 * MIB), 1, None);
    assert_eq!(
        finding(&advice, Check::RetentionMet).severity,
        Severity::Consider
    );
}

#[test]
fn a_roll_already_short_is_not_recommended_again() {
    let mut entries = deletes(DAY, -1, 16 * MIB);
    entries.retain(|found| found.name != "segment.ms");
    entries.push(setting("segment.ms", &HOUR.to_string(), true));
    let stuck = partition(0, MIB, 10_000, 5 * DAY, 4 * DAY);
    let advice = advise(vec![stuck], &entries, 1, None);
    let found = finding(&advice, Check::RetentionMet);
    assert_eq!(found.change, None);
    assert!(found.detail.contains("already short"), "{}", found.detail);
}

#[test]
fn an_empty_topic_misses_no_retention_and_gets_no_invented_cap() {
    let advice = advise(vec![empty(0), empty(1)], &canary_config(), 1, None);
    assert_eq!(
        passed(&advice, Check::RetentionMet),
        "the topic holds no records"
    );
    let found = finding(&advice, Check::ByteCap);
    assert_eq!(found.change, None, "no flow, no number");
    assert!(found.detail.contains("nothing to measure a flow from"));
    assert!(silent(&advice, Check::PartitionSpread));
    assert!(silent(&advice, Check::FutureTimestamps));
}

#[test]
fn a_cap_that_outlasts_the_window_passes_and_says_which_limit_deletes() {
    // 268 B/s into a 10 GiB cap is over a year; a week of retention governs.
    let advice = advise(
        canary_partitions(),
        &deletes(7 * DAY, 10 * GIB, GIB),
        1,
        None,
    );
    let note = passed(&advice, Check::ByteCap);
    assert!(note.contains("10 GiB per partition"), "{note}");
    assert!(
        note.contains("`retention.ms` (7 d) deletes first"),
        "{note}"
    );
}

#[test]
fn a_cap_that_deletes_before_the_time_limit_says_what_it_really_keeps() {
    // A megabyte a second into a 1 GiB cap holds seventeen minutes of a day.
    let busy = partition(0, 2 * GIB, 2_000_000, 2_048 * SECOND, SECOND);
    let advice = advise(vec![busy], &deletes(DAY, GIB, 64 * MIB), 1, None);
    let found = finding(&advice, Check::ByteCap);
    assert!(
        found.title.contains("keeps about 17 min of the 1 d"),
        "{}",
        found.title
    );
    let change = found.change.as_ref().expect("a larger cap");
    assert_eq!(change.setting, "retention.bytes");
    assert_eq!(change.current.as_deref(), Some("1 GiB"));
}

#[test]
fn a_topic_with_no_limit_at_all_says_nothing_deletes() {
    let advice = advise(canary_partitions(), &deletes(-1, -1, GIB), 1, None);
    let found = finding(&advice, Check::ByteCap);
    assert!(
        found.title.starts_with("Nothing is ever deleted"),
        "{}",
        found.title
    );
    assert!(silent(&advice, Check::RetentionMet), "no limit to miss");
}

#[test]
fn a_cap_no_larger_than_a_segment_holds_twice_what_it_says() {
    // `kperf-bench-throttled`, live: 1 GiB of cap behind 1 GiB segments.
    let advice = advise(vec![empty(0)], &deletes(7 * DAY, GIB, GIB), 1, None);
    let found = finding(&advice, Check::CapBelowSegment);
    assert!(
        found
            .title
            .contains("can hold 2 GiB against a byte cap of 1 GiB")
    );
    let change = found.change.as_ref().expect("a smaller segment");
    assert_eq!(change.setting, "segment.bytes");
    assert_eq!(change.recommended, "256 MiB");

    let roomy = advise(vec![empty(0)], &deletes(7 * DAY, 10 * GIB, GIB), 1, None);
    assert!(passed(&roomy, Check::CapBelowSegment).contains("10 segments"));
}

#[test]
fn a_compacted_topic_is_not_asked_for_a_retention_it_does_not_use() {
    let mut entries = canary_config();
    entries.retain(|found| found.name != "cleanup.policy");
    entries.push(setting("cleanup.policy", "compact", true));
    let advice = advise(canary_partitions(), &entries, 1, None);
    assert!(silent(&advice, Check::RetentionMet));
    assert!(silent(&advice, Check::ByteCap));
    assert!(skipped(&advice, Check::Compaction).contains("counts distinct keys"));
}

#[test]
fn a_broker_that_reports_no_configuration_is_skipped_by_name_not_guessed_at() {
    let advice = advise(canary_partitions(), &[], 1, None);
    assert_eq!(
        skipped(&advice, Check::RetentionMet),
        "this broker does not report `cleanup.policy`"
    );
    assert!(skipped(&advice, Check::ByteCap).contains("cleanup.policy"));
    assert!(skipped(&advice, Check::SegmentRoll).contains("segment.bytes"));
    // What needs no configuration still runs.
    assert_eq!(checks(&advice), [Check::PartitionSpread]);
}

// ---------------------------------------------------------------------------
// Replication and leaders
// ---------------------------------------------------------------------------

fn placed(index: i32, leader: i32, replicas: &[i32]) -> PartitionFacts {
    partition(index, 8 * MIB, 10_000, 6 * HOUR, SECOND)
        .with_placement(Some(leader), replicas.iter().copied())
}

fn replicated(min_isr: &str) -> Vec<ConfigEntryDto> {
    let mut entries = deletes(DAY, GIB, 64 * MIB);
    entries.push(setting("min.insync.replicas", min_isr, true));
    entries
}

#[test]
fn one_replica_on_a_cluster_with_three_brokers_is_the_one_to_act_on() {
    let single = vec![placed(0, 0, &[0]), placed(1, 1, &[1])];
    let advice = advise(single, &replicated("1"), 3, None);
    let found = finding(&advice, Check::Replication);
    assert_eq!(found.severity, Severity::Act);
    assert_eq!(
        found.target,
        Target::Cluster,
        "a reassignment, not a setting"
    );
    let change = found.change.as_ref().expect("a count");
    assert_eq!(
        (change.current.as_deref(), change.recommended.as_str()),
        (Some("1"), "3")
    );
    assert_eq!(
        checks(&advice).first(),
        Some(&Check::Replication),
        "act sorts first"
    );
}

#[test]
fn a_minimum_equal_to_the_replica_count_stops_writes_on_any_restart() {
    let three = vec![placed(0, 0, &[0, 1, 2]), placed(1, 1, &[1, 2, 0])];
    let advice = advise(three.clone(), &replicated("3"), 3, None);
    let change = finding(&advice, Check::Replication)
        .change
        .clone()
        .expect("a minimum");
    assert_eq!(change.setting, "min.insync.replicas");
    assert_eq!(change.recommended, "2");

    let advice = advise(three.clone(), &replicated("1"), 3, None);
    let found = finding(&advice, Check::Replication);
    assert!(
        found.title.contains("satisfied by a single replica"),
        "{}",
        found.title
    );

    let advice = advise(three, &replicated("2"), 3, None);
    assert_eq!(
        passed(&advice, Check::Replication),
        "3 replicas, `min.insync.replicas` 2"
    );
}

#[test]
fn unclean_election_is_its_own_finding_beside_the_others() {
    let mut entries = replicated("3");
    entries.push(setting("unclean.leader.election.enable", "true", true));
    let three = vec![placed(0, 0, &[0, 1, 2]), placed(1, 1, &[1, 2, 0])];
    let advice = advise(three, &entries, 3, None);
    let found: Vec<&str> = advice
        .findings
        .iter()
        .filter(|found| found.check == Check::Replication)
        .filter_map(|found| found.change.as_ref())
        .map(|change| change.setting.as_str())
        .collect();
    assert_eq!(
        found,
        ["min.insync.replicas", "unclean.leader.election.enable"]
    );
}

#[test]
fn replicas_a_broker_does_not_describe_pass_with_that_said() {
    let three = vec![placed(0, 0, &[0, 1, 2]), placed(1, 1, &[1, 2, 0])];
    let advice = advise(three, &deletes(DAY, GIB, 64 * MIB), 3, None);
    assert!(passed(&advice, Check::Replication).contains("does not report"));
}

#[test]
fn leaders_off_their_preferred_replica_want_an_election() {
    let moved = vec![
        placed(0, 1, &[0, 1, 2]),
        placed(1, 1, &[1, 2, 0]),
        placed(2, 2, &[2, 0, 1]),
    ];
    let advice = advise(moved, &replicated("2"), 3, None);
    let found = finding(&advice, Check::LeaderSpread);
    assert_eq!(found.partitions, [0]);
    assert!(
        found.title.starts_with("1 of 3 partitions are not led"),
        "{}",
        found.title
    );
    assert!(found.detail.contains("preferred leader election"));
}

#[test]
fn every_partition_assigned_to_one_broker_wants_a_reassignment() {
    let piled = vec![placed(0, 2, &[2, 0, 1]), placed(1, 2, &[2, 1, 0])];
    let advice = advise(piled, &replicated("2"), 3, None);
    let found = finding(&advice, Check::LeaderSpread);
    assert_eq!(found.title, "Broker 2 leads all 2 partitions");
    assert!(found.detail.contains("an election changes nothing"));

    let even = vec![placed(0, 0, &[0, 1, 2]), placed(1, 1, &[1, 2, 0])];
    let advice = advise(even, &replicated("2"), 3, None);
    assert!(passed(&advice, Check::LeaderSpread).contains("2 of 3 brokers"));
}

// ---------------------------------------------------------------------------
// The rest
// ---------------------------------------------------------------------------

#[test]
fn a_record_stamped_ahead_of_the_clock_is_found_at_either_end_or_by_the_scan() {
    let ahead = PartitionFacts::new(0)
        .with_placement(Some(0), [0])
        .with_maybe_bytes(Some(MIB))
        .with_maybe_offsets(Some(0), Some(1_000))
        .with_maybe_timestamps(Some(NOW - HOUR), Some(NOW + 3 * DAY));
    let advice = advise(vec![ahead], &canary_config(), 1, None);
    let found = finding(&advice, Check::FutureTimestamps);
    assert!(found.title.contains("up to 3 d ahead"), "{}", found.title);
    assert_eq!(found.partitions, [0]);
    let change = found.change.as_ref().expect("the broker's clock");
    assert_eq!(change.recommended, "LogAppendTime");

    // In the middle of the log, where only a scan looks.
    let mut middle = scan(10_000, 10_000, 0, 1_000_000);
    middle.total_stats.max_timestamp = Some(NOW + 2 * HOUR);
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&middle));
    assert!(
        finding(&advice, Check::FutureTimestamps)
            .title
            .contains("2 h ahead")
    );
}

#[test]
fn a_segment_that_fills_in_seconds_is_sized_to_an_hour_of_flow() {
    // 64 MiB a second into 64 MiB segments: one a second.
    let fast = partition(0, 64 * 600 * MIB, 6_000_000, 601 * SECOND, SECOND);
    let advice = advise(vec![fast], &deletes(DAY, -1, 64 * MIB), 1, None);
    let found = finding(&advice, Check::SegmentRoll);
    assert_eq!(
        found.title,
        "A segment fills in 1 s on the busiest partition"
    );
    let change = found.change.as_ref().expect("a larger segment");
    assert_eq!(
        change.recommended, "1 GiB",
        "an hour would be more; this is the ceiling"
    );
}

#[test]
fn a_fast_roll_already_at_the_ceiling_is_left_alone() {
    let fast = partition(0, 600 * GIB, 6_000_000, 600 * SECOND, SECOND);
    let advice = advise(vec![fast], &deletes(DAY, -1, GIB), 1, None);
    assert!(passed(&advice, Check::SegmentRoll).contains("1 GiB"));
}

#[test]
fn most_of_the_disk_not_being_payload_is_a_producer_finding() {
    // The canary, scanned: 96 bytes carried, 268 occupied.
    let scanned = scan(174_602, 174_602, 0, 16_761_600);
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&scanned));
    let found = finding(&advice, Check::RecordOverhead);
    assert_eq!(found.target, Target::Producer);
    assert!(
        found.title.starts_with("64% of this topic's disk"),
        "{}",
        found.title
    );
    assert!(
        found.title.contains("carries 96 B and occupies 268 B"),
        "{}",
        found.title
    );
    assert!(advice.measured.with_analysis);
}

#[test]
fn what_a_scan_went_into_says_so_and_nothing_else_does() {
    // The flag a client merges two answers by: the route's, which cannot see
    // a scan, and the analysis's, which can.
    let scanned = scan(174_602, 174_602, 0, 16_761_600);
    let with = advise(canary_partitions(), &canary_config(), 1, Some(&scanned));
    let from_scan: Vec<Check> = with
        .findings
        .iter()
        .filter(|found| found.from_analysis)
        .map(|found| found.check)
        .collect();
    assert_eq!(from_scan, [Check::PartitionSpread, Check::RecordOverhead]);

    let without = advise(canary_partitions(), &canary_config(), 1, None);
    assert!(without.findings.iter().all(|found| !found.from_analysis));
    assert!(without.passed.iter().all(|found| !found.from_analysis));

    let compressed = scan(174_602, 174_602, 0, 200_000_000);
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&compressed));
    assert!(
        advice
            .passed
            .iter()
            .any(|found| found.check == Check::RecordOverhead && found.from_analysis)
    );
}

#[test]
fn a_disk_smaller_than_its_payload_passes() {
    let compressed = scan(174_602, 174_602, 0, 200_000_000);
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&compressed));
    assert!(passed(&advice, Check::RecordOverhead).contains("23% of the key and value"));
}

#[test]
fn a_sample_is_not_the_topic_and_its_ratios_are_not_used() {
    let mut sample = scan(9_000, 9_000, 0, 864_000);
    sample.complete = false;
    sample.stopped_by = AnalysisStop::MessageCap;
    sample.scanned_fraction = Some(0.05);
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&sample));
    assert!(skipped(&advice, Check::RecordOverhead).contains("the last one read 5%"));

    sample.scanned_fraction = None;
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&sample));
    assert!(skipped(&advice, Check::RecordOverhead).contains("read a sample"));
}

#[test]
fn a_scan_that_stopped_a_few_records_short_of_a_moving_log_end_still_counts() {
    // What the statistics page produces by default on a topic being written
    // to: capped at the count it showed, which the log had already passed.
    let mut nearly = scan(174_602, 174_602, 0, 16_761_600);
    nearly.complete = false;
    nearly.stopped_by = AnalysisStop::MessageCap;
    nearly.scanned_fraction = Some(0.999);
    let advice = advise(canary_partitions(), &canary_config(), 1, Some(&nearly));
    let found = finding(&advice, Check::RecordOverhead);
    assert!(
        found.title.starts_with("64% of this topic's disk"),
        "{}",
        found.title
    );
}

#[test]
fn a_compacted_topic_holding_mostly_superseded_copies_is_behind() {
    let mut entries = canary_config();
    entries.retain(|found| found.name != "cleanup.policy");
    entries.push(setting("cleanup.policy", "compact", true));
    entries.push(setting("min.cleanable.dirty.ratio", "0.5", false));

    let behind = scan(100_000, 0, 5_000, 10_000_000);
    let advice = advise(canary_partitions(), &entries, 1, Some(&behind));
    let found = finding(&advice, Check::Compaction);
    assert!(
        found.title.starts_with("About 95% of the retained records"),
        "{}",
        found.title
    );
    assert!(
        found
            .evidence
            .iter()
            .any(|row| row.label == "`min.cleanable.dirty.ratio`")
    );

    let clean = scan(100_000, 0, 90_000, 10_000_000);
    let advice = advise(canary_partitions(), &entries, 1, Some(&clean));
    assert!(passed(&advice, Check::Compaction).contains("about 10%"));
}

#[test]
fn writes_spread_evenly_pass() {
    let even: Vec<PartitionFacts> = (0..4)
        .map(|index| partition(index, 8 * MIB, 10_000, 6 * HOUR, SECOND))
        .collect();
    let advice = advise(even, &canary_config(), 1, None);
    assert_eq!(
        passed(&advice, Check::PartitionSpread),
        "the last 24 h of writes are spread over 4 of 4 partitions"
    );
}

#[test]
fn a_topic_nobody_wrote_to_today_is_judged_on_what_it_holds() {
    let old = vec![
        partition(0, 64 * MIB, 10_000, 5 * DAY, 3 * DAY),
        empty(1),
        empty(2),
        empty(3),
    ];
    let advice = advise(old, &deletes(30 * DAY, GIB, 64 * MIB), 1, None);
    assert_eq!(
        finding(&advice, Check::PartitionSpread).title,
        "The retained records sit on 1 of 4 partitions"
    );
    assert!(!advice.measured.in_use_is_recent);
}

#[test]
fn too_little_data_is_not_a_skew() {
    let tiny = vec![partition(0, 4_096, 10, HOUR, SECOND), empty(1)];
    let advice = advise(tiny, &canary_config(), 1, None);
    assert!(skipped(&advice, Check::PartitionSpread).contains("too little data"));
}

#[test]
fn the_wire_names_are_the_ones_a_client_keys_on() {
    let advice = advise(canary_partitions(), &canary_config(), 1, None);
    let json = serde_json::to_value(&advice).expect("serialises");
    assert_eq!(json["findings"][0]["check"], "retentionMet");
    assert_eq!(json["findings"][0]["category"], "safety");
    assert_eq!(json["findings"][0]["severity"], "act");
    assert_eq!(json["findings"][0]["target"], "topicConfig");
    assert_eq!(json["findings"][2]["category"], "performance");
    assert_eq!(json["measured"]["partitionsInUse"], 1);
    assert_eq!(json["skipped"][0]["label"], "replication");
}
