/**
 * How a nav row reads when the thing it leads to is not answering.
 *
 * One rule for every kind kaas-ui dials — a Kafka cluster, a Connect cluster,
 * a schema registry — and it lives here because it used to live nowhere: each
 * row decided for itself, so a cluster that was down went dim and a Connect
 * cluster that was just as down kept its full weight beside it. Same outage,
 * two renderings, and the difference meant nothing.
 *
 * The row stays a link. Dim says "not answering", not "nothing here": the page
 * behind it is where the reason is.
 */
export const NAV_DOWN = "text-sidebar-foreground/55"
