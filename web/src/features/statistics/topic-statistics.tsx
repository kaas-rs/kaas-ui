// The statistics tab: an on-demand full-topic analysis.
//
// Not a metrics dashboard. Pressing start opens an `EventSource` on the
// analysis route, which reads every record from the beginning and folds
// statistics server-side; this component renders the progress frames and then
// the one terminal result. Closing the stream — leaving the tab, pressing
// stop — is the cancellation; there is no verb for it and none is needed.
//
// The finished result goes into the TanStack Query cache under the topic's
// key, for the rest of the session. That is deliberately unlike the message
// stream, whose rows must never enter the cache: a result is a terminal
// value, not a stream, so revisiting the tab is instant and costs no
// server-side store. The trade, made openly: the cache is per-browser, so two
// people analysing the same topic scan it twice.
//
// Two numbers lie unless labelled: the unique counts and the percentiles are
// sketch estimates, and every rendering of them here carries the ≈ and a note
// saying so. A p99 read as exact gets used to justify a partitioning decision.
//
// The tab is two pages. A rail on the right navigates between them — the
// scan and what it folded, and the advisor — and which one is open lives in
// the URL beside the tab. The rail is there from the first paint: the advisor
// measures for itself and needs no scan, so neither page waits on the other.
// A scan in flight keeps running while the advisor is open, because the hook
// that owns it lives here and not in the page being switched away from.

import type {
  AnalysisProgress,
  ResourceError,
  TopicAnalysis,
  TopicDetail,
} from "@/api/types"
import type { TopicSearch } from "@/features/messages/search"
import { Button } from "@/components/ui/button"
import { Card, CardContent } from "@/components/ui/card"
import { ErrorChips } from "@/components/domain"

import { Advisor } from "./advisor"
import { AnalysisRail } from "./analysis-rail"
import { AnalysisResult } from "./analysis-result"
import { RunningCard } from "./running-card"
import { StartCard } from "./start-card"
import { useTopicAnalysis } from "./use-topic-analysis"

export type Phase =
  | { kind: "idle" }
  | { kind: "running"; progress: AnalysisProgress | null }
  | { kind: "done"; result: TopicAnalysis }
  | { kind: "failed"; error: ResourceError }

export function TopicStatistics({
  envId,
  clusterId,
  topic,
  info,
  search,
  onSearch,
}: {
  envId: string
  clusterId: string
  topic: string
  info: TopicDetail
  /**
   * The topic page's URL state, passed whole rather than field by field —
   * the same shape the message browser takes.
   */
  search: TopicSearch
  onSearch(next: Partial<TopicSearch>): void
}) {
  const {
    phase,
    setPhase,
    start,
    stop,
    recordCap,
    setRecordCap,
    minuteCap,
    setMinuteCap,
  } = useTopicAnalysis({ envId, clusterId, topic, info })

  return (
    // The rail first in the DOM and on the right from `sm` up:
    // `flex-row-reverse` gets the placement without costing a screen reader —
    // or a phone, where it lands above the content it steers.
    <div className="flex flex-col gap-6 sm:flex-row-reverse sm:items-start">
      <AnalysisRail
        active={search.view}
        onSelect={(next) => onSearch({ view: next })}
      />
      <div className="min-w-0 flex-1">
        {search.view === "advisor" ? (
          <Advisor
            envId={envId}
            clusterId={clusterId}
            topic={topic}
            analysis={phase.kind === "done" ? phase.result : null}
            onOpenStatistics={() => onSearch({ view: "statistics" })}
          />
        ) : (
          <div className="space-y-6">
            {phase.kind === "idle" ? (
              <StartCard
                info={info}
                envId={envId}
                clusterId={clusterId}
                topic={topic}
                recordCap={recordCap}
                minuteCap={minuteCap}
                onRecordCap={setRecordCap}
                onMinuteCap={setMinuteCap}
                onStart={start}
              />
            ) : null}
            {phase.kind === "running" ? (
              <RunningCard
                progress={phase.progress}
                onStop={() => {
                  stop()
                  setPhase({ kind: "idle" })
                }}
              />
            ) : null}
            {phase.kind === "failed" ? (
              <Card>
                <CardContent className="space-y-3">
                  <ErrorChips errors={[phase.error]} />
                  <Button size="sm" variant="outline" onClick={start}>
                    try again
                  </Button>
                </CardContent>
              </Card>
            ) : null}
            {phase.kind === "done" ? (
              <AnalysisResult result={phase.result} onRerun={start} />
            ) : null}
          </div>
        )}
      </div>
    </div>
  )
}
