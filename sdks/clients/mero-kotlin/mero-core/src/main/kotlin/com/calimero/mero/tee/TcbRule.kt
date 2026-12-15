package com.calimero.mero.tee

/**
 * A release's TCB status list is `["uptodate"]`, or `["uptodate", "outofdate"]` when the release
 * carries a non-blank `tcb_recovery_ack` (an emergency TCB recovery). Nothing else.
 */
internal fun requireTcbRecoveryAck(
    statuses: List<String>,
    ack: String?,
    source: String,
) {
    val listed = statuses.map { it.trim().lowercase() }.toSet()
    val known = listed.all { it == "uptodate" || it == "outofdate" }
    if ("uptodate" !in listed || !known || ("outofdate" in listed && ack.isNullOrBlank())) {
        throw TeeTrustException(
            "$source allows TCB statuses $statuses; only [\"uptodate\"], or with a " +
                "tcb_recovery_ack [\"uptodate\", \"outofdate\"], is accepted",
        )
    }
}
