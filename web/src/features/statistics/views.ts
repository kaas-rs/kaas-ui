// The statistics tab's sub-pages, in one list.
//
// A registry rather than a switch scattered across the render: adding a
// sub-page is one entry here plus one branch in `topic-statistics.tsx`, and
// the rail, the URL schema and the fallback all follow from the list without
// being touched. The order here is the order the rail shows.
//
// Both sub-pages are always there. The advisor used to wait for an analysis,
// because the advice was derived from one; it now reads what it needs itself,
// so the rail is navigation from the first paint and not a reward for
// pressing start.

/** In the URL, so a link opens on the sub-page it was sent about. */
export const ANALYSIS_VIEWS = ["statistics", "advisor"] as const

export type AnalysisView = (typeof ANALYSIS_VIEWS)[number]

/** The one a link with no `view` opens on, and the fallback for an absent one. */
export const DEFAULT_ANALYSIS_VIEW: AnalysisView = "statistics"

export type AnalysisViewEntry = {
  id: AnalysisView
  /** The rail's label. */
  label: string
  /** One line under it, saying what is on the page. */
  hint: string
}

export const ANALYSIS_VIEW_ENTRIES: AnalysisViewEntry[] = [
  {
    id: "statistics",
    label: "Statistics",
    hint: "scan the topic and fold its records",
  },
  {
    id: "advisor",
    label: "Advisor",
    hint: "what to change, for safety and performance",
  },
]
