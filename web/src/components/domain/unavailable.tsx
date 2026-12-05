import type { ReactNode } from "react"

import { Card } from "@/components/ui/card"

/**
 * The page for something kaas-ui dials that is not answering.
 *
 * One component for every kind, because the reader's question is the same
 * whichever kind it is: what is down, what did the far end say, and will it
 * come back by itself. A Kafka cluster used to answer that with this card
 * while a Connect cluster answered with its ordinary page drawn in dashes — a
 * header, five empty counts and two tabs that each failed separately — which
 * is the same outage told as five small ones.
 *
 * The children are the one part that differs: who retries, and when. A
 * cluster's connector does it in the background; a Connect cluster is asked
 * again by the page. Each caller says which is true for it rather than this
 * component promising something on their behalf.
 */
export function Unavailable({
  name,
  error,
  children,
}: {
  /** What is down, as the reader knows it. */
  name: string
  /** What went wrong, in the far end's words. */
  error: string
  /** What happens next. */
  children: ReactNode
}) {
  return (
    <Card className="p-5">
      <p className="mb-1 font-medium text-danger">{name} is not available</p>
      <p className="text-[13px] break-words text-ink-muted">{error}</p>
      <p className="mt-3 text-[13px] text-ink-muted">{children}</p>
    </Card>
  )
}
