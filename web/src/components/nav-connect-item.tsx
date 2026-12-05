import { Link, useRouterState } from "@tanstack/react-router"

import { useConnectCluster } from "@/api/client"
import type { ConnectClusterCard } from "@/api/types"
import { RESOURCE_KINDS } from "@/components/domain"
import { NAV_DOWN } from "@/components/nav-down"
import { SidebarMenuButton, SidebarMenuItem } from "@/components/ui/sidebar"
import { cn } from "@/lib/utils"

/**
 * A Connect cluster: one row, and it goes somewhere.
 *
 * Built like the registry row and for the same reason — a thing kaas-ui
 * dials, beside the clusters rather than inside one.
 *
 * It asks the workers itself rather than reading the fleet's card, and that is
 * the difference from a Kafka cluster, whose connector retries in the
 * background whether anyone is looking or not. Nothing probes a Connect
 * cluster until something asks it a question, so the fleet's card says
 * `unprobed` — which renders as a healthy row — until somebody opens the fleet
 * or this cluster's page. A row that only learns its target is down after you
 * have been there is not telling you anything.
 *
 * The question is the one the fleet tile and the page already ask, under the
 * same query key, so three components on screen are one request. The server
 * answers a healthy cluster from its caches and a dead one from its backoff:
 * a nav row asking costs the workers nothing they were not already being
 * asked.
 */
export function NavConnectItem({
  envId,
  card,
}: {
  envId: string
  card: ConnectClusterCard
}) {
  const Icon = RESOURCE_KINDS.kafka_connect.icon
  const pathname = useRouterState({
    select: (state) => state.location.pathname,
  })
  const detail = useConnectCluster(envId, card.id)
  // The card the workers just answered with beats the one the fleet was
  // assembled from — the same rule, for the same reason, as the fleet tile.
  const live = detail.data?.card ?? card
  const broken =
    live.status === "unreachable" || live.status === "misconfigured"

  return (
    <SidebarMenuItem>
      <SidebarMenuButton
        isActive={pathname.startsWith(
          `/environments/${envId}/connect-clusters/${card.id}`
        )}
        tooltip={
          broken
            ? `${card.name} — ${live.status}`
            : `${card.name} — ${card.url}`
        }
        className={cn(broken && NAV_DOWN)}
        render={
          <Link
            to="/environments/$envId/connect-clusters/$connectId"
            params={{ envId, connectId: card.id }}
            search={{ listing: "connectors" }}
          />
        }
      >
        <Icon aria-hidden />
        <span className="truncate">{card.name}</span>
        {/* `text-warn`, not `text-warn-ink`: the ink is the dark amber that
            reads on paper, and this band is dark in both modes — on it the
            mark was all but invisible in light mode. */}
        {broken ? (
          <span
            className="text-warn ml-auto text-[10px]"
            title={live.error ?? live.status}
          >
            {live.status === "misconfigured" ? "!" : "?"}
          </span>
        ) : null}
      </SidebarMenuButton>
    </SidebarMenuItem>
  )
}
