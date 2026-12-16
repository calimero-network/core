package com.calimero.mero.tee

/** A release's TCB status list is `["uptodate"]` or `["uptodate", "outofdate"]`. Nothing else. */
internal fun requireTcbList(
    statuses: List<String>,
    source: String,
) {
    val listed = statuses.map { it.trim().lowercase() }.toSet()
    if ("uptodate" !in listed || !listed.all { it == "uptodate" || it == "outofdate" }) {
        throw TeeTrustException("$source allows TCB statuses $statuses; only [\"uptodate\"] or [\"uptodate\", \"outofdate\"] is accepted")
    }
}
