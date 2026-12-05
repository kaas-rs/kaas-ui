//! The advisor's route, and the reads behind it.
//!
//! [`kaas_ui_core::advisor`] is the arithmetic and knows nothing of a
//! cluster. This is the I/O: one topic's configuration, its sizes, both ends
//! of every partition, and the timestamp of the record at each of those ends.
//! Everything is O(partitions) and nothing depends on how much the topic
//! holds, which is what lets the advice render without a scan.
//!
//! **Every read is allowed to fail on its own.** A describe that times out
//! leaves its checks skipped, each naming the input it missed; a partition
//! whose end read did not answer is a partition with no timestamps. The
//! advice still arrives, narrower, and the envelope names what failed —
//! rule 5, one level down from a list.
//!
//! **Two records per partition are read and only their timestamps leave.**
//! That is still a read of records, so the route spends the same grant the
//! message routes spend and writes an audit entry, for the reason the
//! analysis does: the aggregate discloses no payload, but the read happens.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use futures::StreamExt;
use kaas_ui_auth::Kind;
use kaas_ui_core::ResourceError;
use kaas_ui_core::advisor::{Advice, Facts, PartitionFacts};
use kaas_ui_core::analysis::TopicAnalysis;
use kaas_ui_core::dto::ConfigEntryDto;
use kaas_ui_core::envelope::Envelope;
use kafka_admin::ConfigResource;
use kafka_admin::types::oks;
use kafka_read::{ScanEvent, ScanSpec, StartPosition, TailSpec};

use crate::{ApiError, ApiResult, AppState, Caller};

/// How long any one of the reads may take.
///
/// Shorter than the request timeout everywhere else: advice is worth a few
/// seconds and not twenty, and a read that is slow because an analysis holds
/// the broker's connection should cost its own checks rather than the page.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the oldest-record reads may take, all of them together.
const HEADS_TIMEOUT: Duration = Duration::from_secs(8);

/// How many oldest-record reads run at once.
///
/// Each is one small fetch on the leader's shared connection. A topic with a
/// hundred partitions should not put a hundred of them in flight.
const HEADS_AT_ONCE: usize = 8;

/// `GET /api/environments/{env}/clusters/{id}/topics/{topic}/advice`
///
/// What to change about one topic, for safety and for performance, from what
/// the cluster reports about it now. No scan: see the module documentation.
#[utoipa::path(
    get,
    path = "/api/environments/{env}/clusters/{id}/topics/{topic}/advice",
    params(
        ("env" = String, Path, description = "Environment id"),
        ("id" = String, Path, description = "Cluster id"),
        ("topic" = String, Path, description = "Topic name"),
    ),
    responses(
        (status = 200, description = "The advice, with whatever could not be read named beside it", body = Envelope<Advice>),
        (status = 404, description = "No such topic, or not one this caller may see"),
    ),
    tag = "analysis",
)]
pub async fn advice(
    State(state): State<AppState>,
    caller: Caller,
    Path((env, id, topic)): Path<(String, String, String)>,
) -> ApiResult<Json<Envelope<Advice>>> {
    let (handle, admin) = state.connected(&env, &id, &caller)?;
    // The record at each end of every partition is read for its timestamp.
    // Nothing of it but the timestamp leaves, and the read still happens.
    caller.require_topic(&id, &handle.labels, &topic)?;
    state.record_read(&caller.reading(&id, &topic, Kind::Advice))?;

    let snapshot_age = admin.cluster().snapshot().age();
    let (advice, errors) = gather(&admin, &topic, None)
        .await
        .ok_or_else(|| ApiError::not_found(format!("no topic {topic:?} on cluster {id:?}")))?;

    Ok(Json(
        Envelope::new(vec![advice])
            .with_errors(errors)
            .with_snapshot_age(snapshot_age),
    ))
}

/// Read what the advisor needs about `topic` and build its advice.
///
/// `None` only when the topic is not in the metadata snapshot. Everything
/// else degrades, and the second half of the pair says how.
///
/// `scan` is a finished analysis of the same topic, when the caller has one:
/// the analysis route passes its own result, so the advice it attaches has
/// the checks only a scan can run.
pub(crate) async fn gather(
    admin: &kafka_admin::Admin,
    topic: &str,
    scan: Option<&TopicAnalysis>,
) -> Option<(Advice, Vec<ResourceError>)> {
    let snapshot = admin.cluster().snapshot();
    let info = snapshot.topic(topic)?;
    let brokers = snapshot.brokers().len();
    let mut errors = Vec::new();

    let entries: Vec<ConfigEntryDto> = match tokio::time::timeout(
        READ_TIMEOUT,
        admin.describe_configs_documented(vec![ConfigResource::topic(topic.to_owned())]),
    )
    .await
    {
        Ok(Ok(described)) => {
            for (_, error) in kafka_admin::types::errs(&described) {
                errors.push(ResourceError::new(topic, error));
            }
            oks(&described)
                .flat_map(|(_, found)| found.iter().map(ConfigEntryDto::from))
                .collect()
        }
        Ok(Err(error)) => {
            errors.push(ResourceError::new(topic, &error));
            Vec::new()
        }
        Err(_) => {
            errors.push(timed_out(topic, "DescribeConfigs"));
            Vec::new()
        }
    };

    // The leader's copy of each partition. Zero beside a non-zero replicated
    // total means no reported copy was the leader's, which is an absence and
    // not an empty partition — the read kaas-lib's own documentation asks for.
    let sizes: BTreeMap<i32, i64> =
        match tokio::time::timeout(READ_TIMEOUT, admin.topic_size(topic)).await {
            Ok(Ok(size)) => size
                .partitions
                .iter()
                .filter(|partition| partition.logical_bytes > 0 || partition.replicated_bytes == 0)
                .map(|partition| (partition.partition, partition.logical_bytes))
                .collect(),
            Ok(Err(error)) => {
                errors.push(ResourceError::new(topic, &error));
                BTreeMap::new()
            }
            Err(_) => {
                errors.push(timed_out(topic, "DescribeLogDirs"));
                BTreeMap::new()
            }
        };

    // The newest record of every partition, and both ends of its log: the
    // backward walk measures those bounds before it reads, so one call
    // answers what would otherwise be two `ListOffsets` and a fetch.
    let tails: BTreeMap<i32, Tail> = {
        let spec =
            TailSpec::new(topic.to_owned(), info.partitions.len().max(1)).with_initial_step(1);
        match tokio::time::timeout(READ_TIMEOUT, kafka_read::tail(admin.cluster(), &spec)).await {
            Ok(Ok(tails)) => tails
                .into_iter()
                .map(|tail| {
                    (
                        tail.partition,
                        Tail {
                            log_start: tail.log_start,
                            log_end: tail.log_end,
                            newest_ms: tail
                                .records
                                .last()
                                .map(|record| record.timestamp)
                                .filter(|stamp| *stamp >= 0),
                        },
                    )
                })
                .collect(),
            Ok(Err(error)) => {
                errors.push(ResourceError::new(topic, &error));
                BTreeMap::new()
            }
            Err(_) => {
                errors.push(timed_out(topic, "the newest-record read"));
                BTreeMap::new()
            }
        }
    };

    // The oldest record of every partition that holds one. A partition whose
    // ends are unknown is tried too: an empty scan costs one round trip, and
    // skipping it would turn one failed read into two missing measurements.
    let wanted: Vec<i32> = info
        .partitions
        .iter()
        .map(|partition| partition.partition)
        .filter(|partition| {
            tails
                .get(partition)
                .is_none_or(|tail| tail.log_end > tail.log_start)
        })
        .collect();
    let heads = oldest_timestamps(admin, topic, wanted, &mut errors).await;

    let partitions: Vec<PartitionFacts> = info
        .partitions
        .iter()
        .map(|partition| {
            let tail = tails.get(&partition.partition);
            PartitionFacts::new(partition.partition)
                .with_placement(partition.leader, partition.replicas.iter().copied())
                .with_maybe_bytes(sizes.get(&partition.partition).copied())
                .with_maybe_offsets(
                    tail.map(|found| found.log_start),
                    tail.map(|found| found.log_end),
                )
                .with_maybe_timestamps(
                    heads.get(&partition.partition).copied(),
                    tail.and_then(|found| found.newest_ms),
                )
        })
        .collect();

    let facts = Facts::new(topic, now_ms(), brokers, partitions, &entries).with_maybe_scan(scan);
    Some((Advice::build(&facts), errors))
}

/// What the backward walk learned about one partition.
#[derive(Debug, Clone, Copy)]
struct Tail {
    log_start: i64,
    log_end: i64,
    newest_ms: Option<i64>,
}

/// What became of one partition's oldest-record read.
#[derive(Debug)]
enum Head {
    /// It answered: the timestamp, or `None` for a partition with no record
    /// or a record with no stamp.
    Read(Option<i64>),
    /// It failed.
    Failed(Box<ResourceError>),
    /// It was still running when the time for all of them ran out.
    Late,
}

/// The timestamp of the oldest retained record of each partition.
///
/// One bounded scan per partition — the scan's limit is a total, so one scan
/// over every partition would return the first record of whichever partition
/// answered first. A partition that fails or runs out of time is absent from
/// the map, and one error says how many were.
async fn oldest_timestamps(
    admin: &kafka_admin::Admin,
    topic: &str,
    partitions: Vec<i32>,
    errors: &mut Vec<ResourceError>,
) -> BTreeMap<i32, i64> {
    let asked = partitions.len();
    let deadline = tokio::time::Instant::now() + HEADS_TIMEOUT;
    let found: Vec<(i32, Head)> = futures::stream::iter(partitions)
        .map(|partition| async move {
            let read = tokio::time::timeout_at(deadline, oldest_timestamp(admin, topic, partition));
            match read.await {
                Ok(Ok(stamp)) => (partition, Head::Read(stamp)),
                Ok(Err(error)) => (partition, Head::Failed(Box::new(error))),
                Err(_) => (partition, Head::Late),
            }
        })
        .buffer_unordered(HEADS_AT_ONCE)
        .collect()
        .await;

    let mut stamps = BTreeMap::new();
    let mut late = 0usize;
    for (partition, outcome) in found {
        match outcome {
            Head::Read(Some(stamp)) => {
                stamps.insert(partition, stamp);
            }
            // An empty partition, or a record whose producer set no stamp.
            Head::Read(None) => {}
            Head::Failed(error) => errors.push(*error),
            Head::Late => late += 1,
        }
    }
    if late > 0 {
        errors.push(timed_out(
            topic,
            &format!("the oldest-record read on {late} of {asked} partition(s)"),
        ));
    }
    stamps
}

async fn oldest_timestamp(
    admin: &kafka_admin::Admin,
    topic: &str,
    partition: i32,
) -> Result<Option<i64>, ResourceError> {
    let named = || format!("{topic}-{partition}");
    let spec = ScanSpec::new(topic.to_owned())
        .with_partitions([partition])
        .with_from(StartPosition::Earliest)
        .with_limit(1);
    let scan = kafka_read::scan(admin.cluster(), spec)
        .await
        .map_err(|error| ResourceError::new(named(), &error))?;
    let mut scan = Box::pin(scan);
    while let Some(event) = scan.next().await {
        match event {
            Ok(ScanEvent::Record(record)) => {
                return Ok(Some(record.timestamp).filter(|stamp| *stamp >= 0));
            }
            Ok(ScanEvent::Done(_)) => break,
            Ok(_) => {}
            Err(error) => return Err(ResourceError::new(named(), &error)),
        }
    }
    Ok(None)
}

fn timed_out(topic: &str, what: &str) -> ResourceError {
    ResourceError {
        resource: topic.to_owned(),
        kind: kaas_ui_core::ErrorKind::Timeout,
        code: None,
        code_number: None,
        message: format!("{what} did not answer in time"),
        unsupported_api: None,
        retriable: true,
    }
}

/// Epoch milliseconds, saturating rather than panicking on a clock before 1970.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
