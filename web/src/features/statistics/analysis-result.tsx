import { AlertTriangle } from "lucide-react"

import type { TopicAnalysis } from "@/api/types"
import { Button } from "@/components/ui/button"
import { Card, CardContent } from "@/components/ui/card"
import { ErrorChips, Section, Stat } from "@/components/domain"
import { bytes, count, duration } from "@/lib/format"
import {
  displayTimeZone,
  formatClock,
  useResolvedDateOrder,
} from "@/lib/settings"

import { HourlyChart } from "./hourly-chart"
import { PartitionStatsTable } from "./partition-stats-table"
import { SizeTable } from "./size-table"

/**
 * What a finished scan folded: the statistics sub-page, and only that.
 *
 * The rail and the advisor used to live in here, because the advice was
 * derived from this result and could not exist without it. The advisor now
 * measures for itself, so both moved up to `topic-statistics.tsx` and this is
 * a plain rendering of one value.
 */
export function AnalysisResult({
  result,
  onRerun,
}: {
  result: TopicAnalysis
  onRerun(): void
}) {
  const timeZone = displayTimeZone()
  const dateOrder = useResolvedDateOrder()
  const totals = result.totalStats

  const fractionNote =
    result.scannedFraction !== undefined
      ? ` — about ${Math.round(result.scannedFraction * 100)}% of the retained offset span`
      : ""

  return (
    <div className="space-y-6">
      <ErrorChips errors={result.errors} />
      {result.stoppedBy === "messageCap" ? (
        <p className="text-ink-muted text-[12px]">
          <strong>Capped result.</strong> The scan stopped at its configured
          record cap after {count(totals.totalMsgs)} records{fractionNote};
          every number below describes that sample, read from the beginning of
          the topic.
        </p>
      ) : null}
      {result.stoppedBy === "timeCap" ? (
        <p className="text-warn-ink flex items-start gap-2 text-[12px]">
          <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
          <span>
            <strong>Time-capped result.</strong> The scan hit its minute cap
            after {count(totals.totalMsgs)} records{fractionNote}; every number
            below covers only what was scanned. Raise the cap, or lower the
            record cap, to finish inside it.
          </span>
        </p>
      ) : null}
      {result.stoppedBy === "error" ? (
        <p className="text-warn-ink flex items-start gap-2 text-[12px]">
          <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
          <span>
            <strong>Partial result.</strong> An error ended the scan
            {fractionNote}; the numbers below cover what was read before it, and
            the error is named above.
          </span>
        </p>
      ) : null}

      <div className="space-y-6">
        <>
          {/* The overview: what the run was, and the headline numbers it
                  produced. No heading over it — a card that opens the page and
                  holds its headline figures does not need a word above it
                  saying that it does.

                  Tinted rather than raised, and the tint is the brand accent
                  at a tenth: #E69F67 is ~2:1 on the paper ground, which makes
                  it useless as text and exactly right as a surface — the same
                  reason the rail marks its selected item with it. Every card
                  below is the ordinary raised one, so this reads as the top of
                  the page without a second border weight or a shadow. */}
          <Card className="bg-rust/10 border-rust/40 space-y-4 px-5 py-4">
            <dl className="grid grid-cols-2 gap-x-6 gap-y-3 text-[13px] sm:grid-cols-4">
              <Stat
                label="messages scanned"
                value={count(totals.totalMsgs)}
                hint="records read and folded — on a compacted or transactional topic this is legitimately below the offset span"
              />
              <Stat
                label="payload bytes"
                value={bytes(
                  (totals.keySize?.sum ?? 0) + (totals.valueSize?.sum ?? 0)
                )}
                note="keys + values"
                hint="the bytes actually carried by keys and values, before replication — not the on-disk size"
              />
              <Stat
                label="≈ unique keys"
                value={count(totals.approxUniqKeys)}
                note="estimate"
                hint="distinct keys, from a cardinality sketch (±1.6%) — against the records that carry a key (messages scanned less null keys) it reads as compaction headroom"
              />
              <Stat
                label="≈ unique values"
                value={count(totals.approxUniqValues)}
                note="estimate"
                hint="distinct values, from the same sketch — far below the message count means repeated payloads"
              />
              <Stat
                label="null keys"
                value={count(totals.nullKeys)}
                hint="records written without a key; they partition round-robin and can never be compacted together"
              />
              <Stat
                label="tombstones"
                value={count(totals.nullValues)}
                note="null values"
                hint="records with a null value — deletion markers on a compacted topic, and not the same as an empty value"
              />
              <Stat
                label="no timestamp"
                value={count(totals.missingTimestamps)}
                note={
                  totals.missingTimestamps > 0
                    ? "excluded from the chart"
                    : undefined
                }
                hint="records whose producer set no timestamp; counted here rather than plotted as 1970"
              />
              <Stat
                label="malformed batches"
                value={count(totals.malformedBatches)}
                tone={totals.malformedBatches > 0 ? "warn" : undefined}
                hint="batches that would not decode at the protocol level — skipped and counted, the scan continues past them"
              />
            </dl>
            {/* One line: the window the records span, the clock that
                    stamped them, and when this run happened. To the second
                    rather than the millisecond — a millisecond tells two
                    records apart and says nothing about a range or a clock.

                    The record timestamps are mono because the broker said
                    them; "analysed … in …" is ours, so it is not. */}
            <div className="text-ink-muted flex flex-wrap items-center justify-between gap-x-4 gap-y-2 text-[12px]">
              <p>
                {totals.minTimestamp !== undefined &&
                totals.maxTimestamp !== undefined ? (
                  <>
                    <span className="font-mono">
                      {formatClock(totals.minTimestamp, timeZone, dateOrder)}
                    </span>
                    {" → "}
                    <span className="font-mono">
                      {formatClock(totals.maxTimestamp, timeZone, dateOrder)}
                    </span>
                    {result.clock ? <> · {result.clock}</> : null}
                    {" · "}
                  </>
                ) : null}
                analysed {formatClock(result.startedAt, timeZone, dateOrder)} in{" "}
                {duration(result.finishedAt - result.startedAt)}
              </p>
              <Button size="sm" variant="outline" onClick={onRerun}>
                analyse again
              </Button>
            </div>
          </Card>

          <Section title="Record sizes">
            <Card>
              <CardContent className="space-y-2">
                <SizeTable
                  keySize={totals.keySize}
                  valueSize={totals.valueSize}
                />
                <p className="text-[11px] text-ink-faint">
                  min, avg, max and sum are exact; the percentiles are sketch
                  estimates with a bounded ±4% relative error.
                </p>
              </CardContent>
            </Card>
          </Section>

          {totals.hourlyMsgCounts.length > 0 ? (
            <Section title="Messages per hour">
              <Card>
                <CardContent className="space-y-2">
                  <HourlyChart
                    stats={totals}
                    timeZone={timeZone}
                    clock={result.clock ?? null}
                  />
                </CardContent>
              </Card>
            </Section>
          ) : null}

          <Section title="Per partition">
            <PartitionStatsTable partitions={result.partitionStats} />
          </Section>
        </>
      </div>
    </div>
  )
}
