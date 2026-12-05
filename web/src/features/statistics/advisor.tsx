// The advisor: what to change about this topic, and nothing else.
//
// One list in two groups — safety and performance — and each finding is a
// sentence with the measured numbers in it, at most one change, and the
// evidence. Everything below is laid out, never derived: the checks and their
// thresholds are in `kaas-ui-core/src/advisor/`, because a threshold that
// exists in Rust and again in TypeScript drifts.
//
// It replaced a table of seven sizing profiles. The reader had to say what
// the topic was for before any number appeared, and most of what then
// appeared said "keep". What is here is only what should change, then a line
// per check that ran and found nothing, then the checks that could not run —
// so the page also answers "did it look at X".
//
// It renders without an analysis. The advice route measures flow itself, from
// bytes on disk and one record at each end of every partition. A finished
// analysis adds the checks that need a payload; that is the one piece of
// merging done here, and it is by check name, not by reading a finding.

import { useState } from "react"
import { Check, Copy, RefreshCw } from "lucide-react"

import type {
  Advice,
  AdviceCategory,
  AdviceFinding,
  AdvicePassed,
  AdviceSkipped,
  AdviceTarget,
  TopicAnalysis,
} from "@/api/types"
import { useTopicAdvice } from "@/api/client"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Card, CardContent } from "@/components/ui/card"
import { ErrorChips, Section, Spinner, Stat } from "@/components/domain"
import { byteLimit, bytes, count, span } from "@/lib/format"
import {
  displayTimeZone,
  formatClock,
  useResolvedDateOrder,
} from "@/lib/settings"

import { Ticked } from "./ticked"

/**
 * The fresh advice, with what only an analysis can say laid over it.
 *
 * The route cannot see a scan that lives in this browser's cache, so it skips
 * the checks that need one and answers the others without it. The analysis
 * result carries the same advice built with the scan in hand, and marks each
 * outcome the scan went into. Those replace the fresh outcome of the same
 * check; everything else stays fresh. A rule over a flag and a check name —
 * nothing here knows what any check means.
 */
function withAnalysis(fresh: Advice, scanned: Advice | undefined): Advice {
  if (!scanned) return fresh
  const findings = scanned.findings.filter((entry) => entry.fromAnalysis)
  const passed = scanned.passed.filter((entry) => entry.fromAnalysis)
  const answered = new Set([...findings, ...passed].map((entry) => entry.check))
  if (answered.size === 0) return fresh
  const kept = <T extends { check: AdviceFinding["check"] }>(rows: T[]) =>
    rows.filter((entry) => !answered.has(entry.check))
  return {
    ...fresh,
    measured: { ...fresh.measured, withAnalysis: true },
    findings: [...kept(fresh.findings), ...findings].sort(
      // Worst first, as the server sorts them; stable, so the rest keep the
      // order the checks ran in.
      (a, b) => Number(a.severity !== "act") - Number(b.severity !== "act")
    ),
    passed: [...kept(fresh.passed), ...passed],
    skipped: kept(fresh.skipped),
  }
}

export function Advisor({
  envId,
  clusterId,
  topic,
  analysis,
  onOpenStatistics,
}: {
  envId: string
  clusterId: string
  topic: string
  /** A finished analysis of this topic, when this session has run one. */
  analysis: TopicAnalysis | null
  onOpenStatistics(): void
}) {
  const query = useTopicAdvice(envId, clusterId, topic)
  const fresh = query.data?.items[0]

  if (query.isLoading) return <Spinner label="measuring" />
  if (!fresh) {
    return (
      <Card>
        <CardContent className="space-y-3">
          <p className="text-[13px]">
            The advisor could not read this topic
            {query.error instanceof Error ? `: ${query.error.message}` : "."}
          </p>
          <Button size="sm" variant="outline" onClick={() => query.refetch()}>
            try again
          </Button>
        </CardContent>
      </Card>
    )
  }

  const advice = withAnalysis(fresh, analysis?.advice)
  const needsAnalysis = advice.skipped.some((entry) =>
    entry.reason.startsWith("needs")
  )

  return (
    <>
      <ErrorChips errors={query.data?.errors ?? []} />
      <MeasuredCard
        advice={advice}
        analysedAt={
          advice.measured.withAnalysis ? (analysis?.finishedAt ?? null) : null
        }
        refreshing={query.isFetching}
        onRefresh={() => query.refetch()}
      />

      <Findings
        title="Safety"
        category="safety"
        findings={advice.findings}
        none="nothing to change: what is kept, and for how long, is what the configuration says"
      />
      <Findings
        title="Performance"
        category="performance"
        findings={advice.findings}
        none="nothing to change: the topic is using what the cluster gives it"
      />

      {advice.passed.length > 0 ? (
        <Section title="Checked, nothing to change">
          <CheckList
            rows={advice.passed.map((entry) => ({
              key: entry.check,
              label: entry.label,
              text: entry.note,
            }))}
          />
        </Section>
      ) : null}

      {advice.skipped.length > 0 ? (
        <Section
          title="Could not check"
          actions={
            needsAnalysis ? (
              <Button size="xs" variant="outline" onClick={onOpenStatistics}>
                run the analysis
              </Button>
            ) : null
          }
        >
          <CheckList
            muted
            rows={advice.skipped.map((entry) => ({
              key: entry.check,
              label: entry.label,
              text: entry.reason,
            }))}
          />
        </Section>
      ) : null}
    </>
  )
}

/**
 * The four numbers every finding below rests on.
 *
 * Above the findings rather than inside them, because "on what" is the first
 * question a recommendation raises — and because flow here is an estimate
 * with one stated assumption, which belongs where the number is.
 */
function MeasuredCard({
  advice,
  analysedAt,
  refreshing,
  onRefresh,
}: {
  advice: Advice
  analysedAt: number | null
  refreshing: boolean
  onRefresh(): void
}) {
  const timeZone = displayTimeZone()
  const dateOrder = useResolvedDateOrder()
  const m = advice.measured
  const late =
    m.oldestAgeMs !== null &&
    m.retentionMs !== null &&
    m.oldestAgeMs * 4 > m.retentionMs * 5

  return (
    <Card className="bg-rust/10 border-rust/40 mb-8 space-y-4 px-5 py-4">
      <dl className="grid grid-cols-2 gap-x-6 gap-y-3 text-[13px] sm:grid-cols-4">
        <Stat
          label="written, last 24 h"
          value={bytes(m.bytesPerDay)}
          note={
            m.recordsPerDay === null
              ? undefined
              : `≈ ${count(m.recordsPerDay)} records`
          }
          hint="the topic's flow, estimated: each partition's bytes on disk over the time its records span, for the part of that span inside the last 24 hours. It assumes flow was even across the span"
        />
        <Stat
          label="on disk"
          value={bytes(m.bytes)}
          note={
            m.replicationFactor > 1
              ? `× ${m.replicationFactor} replicas`
              : "one copy"
          }
          hint="the leaders' copies summed — what one replica of the topic holds"
        />
        <Stat
          label="oldest record"
          value={m.oldestAgeMs === null ? "—" : span(m.oldestAgeMs)}
          note={
            m.retentionMs === null
              ? "no time limit"
              : `limit ${span(m.retentionMs)}`
          }
          tone={late ? "warn" : undefined}
          hint="the age of the oldest record any partition still holds, against `retention.ms`"
        />
        <Stat
          label="partitions in use"
          value={
            m.partitionsInUse === null
              ? "—"
              : `${m.partitionsInUse} of ${m.partitions}`
          }
          note={
            m.partitionsInUse === null
              ? undefined
              : m.inUseIsRecent
                ? "last 24 h"
                : "retained"
          }
          hint="partitions holding at least 1% of the last 24 hours of writes — or of what is retained, when nothing was written in that time"
        />
      </dl>
      <div className="text-ink-muted flex flex-wrap items-center justify-between gap-x-4 gap-y-2 text-[12px]">
        <p>
          measured {formatClock(advice.measuredAt, timeZone, dateOrder)}
          {m.historyMs !== null ? <> · {span(m.historyMs)} of history</> : null}
          {m.retentionBytes !== null ? (
            <> · byte cap {byteLimit(m.retentionBytes)} per partition</>
          ) : null}
          {analysedAt !== null ? (
            <>
              {" "}
              · with the analysis from{" "}
              {formatClock(analysedAt, timeZone, dateOrder)}
            </>
          ) : null}
        </p>
        <Button
          size="sm"
          variant="outline"
          onClick={onRefresh}
          disabled={refreshing}
        >
          <RefreshCw aria-hidden />
          measure again
        </Button>
      </div>
    </Card>
  )
}

function Findings({
  title,
  category,
  findings,
  none,
}: {
  title: string
  category: AdviceCategory
  findings: AdviceFinding[]
  none: string
}) {
  const mine = findings.filter((entry) => entry.category === category)
  return (
    <Section title={title}>
      {mine.length === 0 ? (
        <p className="text-ink-muted text-[13px]">{none}</p>
      ) : (
        <div className="space-y-3">
          {mine.map((entry, index) => (
            // A check may find more than one thing — replication does — so
            // the check name alone is not a key.
            <FindingCard key={`${entry.check}-${index}`} finding={entry} />
          ))}
        </div>
      )}
    </Section>
  )
}

const TARGETS: Record<AdviceTarget, string> = {
  topicConfig: "topic setting",
  producer: "producer",
  cluster: "cluster",
}

function FindingCard({ finding }: { finding: AdviceFinding }) {
  const acts = finding.severity === "act"
  return (
    <Card className={acts ? "border-warn" : undefined}>
      <CardContent className="space-y-3">
        <div className="flex flex-wrap items-baseline gap-2">
          <Badge
            className={
              acts
                ? "bg-warn-soft text-warn-ink"
                : "bg-surface-sunken text-ink-muted"
            }
          >
            {acts ? "act" : "consider"}
          </Badge>
          <h3 className="text-[14px] font-semibold">
            <Ticked text={finding.title} />
          </h3>
        </div>

        {finding.change ? (
          <ChangeLine finding={finding} />
        ) : (
          <p className="text-ink-faint text-[11px]">
            changed at the {TARGETS[finding.target]}
          </p>
        )}

        <dl className="grid grid-cols-1 gap-x-6 gap-y-1 text-[12px] sm:grid-cols-2">
          {finding.evidence.map((row) => (
            <div key={row.label} className="flex justify-between gap-4">
              <dt className="text-ink-muted">
                <Ticked text={row.label} />
              </dt>
              <dd className="text-right font-mono">{row.value}</dd>
            </div>
          ))}
        </dl>

        <p className="text-ink-muted max-w-prose text-[12px] leading-relaxed">
          <Ticked text={finding.detail} />
        </p>

        {finding.partitions && finding.partitions.length > 0 ? (
          <p className="text-ink-faint text-[11px]">
            partitions:{" "}
            <span className="font-mono">{finding.partitions.join(", ")}</span>
          </p>
        ) : null}
      </CardContent>
    </Card>
  )
}

/**
 * The change, as the one line somebody copies.
 *
 * Mono, because it is what gets typed into a configuration file; the value in
 * the broker's own units sits behind the copy button rather than on screen,
 * where `50331648` is a number nobody reads.
 */
function ChangeLine({ finding }: { finding: AdviceFinding }) {
  const change = finding.change
  const [copied, setCopied] = useState(false)
  if (!change) return null
  const line =
    change.value === undefined ? null : `${change.setting}=${change.value}`

  return (
    <div className="border-line-strong bg-surface-sunken flex flex-wrap items-center gap-x-3 gap-y-1 rounded-md border px-3 py-2 text-[13px]">
      <span className="font-mono font-medium">{change.setting}</span>
      <span className="text-ink-muted font-mono">{change.current ?? "—"}</span>
      <span aria-hidden className="text-ink-faint">
        →
      </span>
      <span className="font-mono font-semibold">{change.recommended}</span>
      <span className="text-ink-faint ml-auto text-[11px]">
        {TARGETS[finding.target]}
      </span>
      {line ? (
        <Button
          size="xs"
          variant="outline"
          title={line}
          onClick={() => {
            void navigator.clipboard?.writeText(line).then(() => {
              setCopied(true)
              window.setTimeout(() => setCopied(false), 1500)
            })
          }}
        >
          {copied ? <Check aria-hidden /> : <Copy aria-hidden />}
          {copied ? "copied" : "copy"}
        </Button>
      ) : null}
    </div>
  )
}

function CheckList({
  rows,
  muted,
}: {
  rows: Array<{
    key: AdvicePassed["check"] | AdviceSkipped["check"]
    label: string
    text: string
  }>
  muted?: boolean
}) {
  return (
    <ul className="divide-line divide-y rounded-md border text-[12px]">
      {rows.map((row) => (
        <li
          key={row.key}
          className="flex flex-col gap-x-4 gap-y-0.5 px-3 py-2 sm:flex-row sm:items-baseline"
        >
          <span
            className={
              muted
                ? "text-ink-muted w-48 shrink-0"
                : "w-48 shrink-0 font-medium"
            }
          >
            {row.label}
          </span>
          <span className="text-ink-muted">
            <Ticked text={row.text} />
          </span>
        </li>
      ))}
    </ul>
  )
}
