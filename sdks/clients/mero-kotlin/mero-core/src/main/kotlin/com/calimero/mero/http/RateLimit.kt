package com.calimero.mero.http

import com.calimero.mero.RateLimited
import kotlinx.coroutines.delay

private const val MAX_RETRY_AFTER_SECONDS = 30L // the longest a 429 is waited out
private const val MAX_RATE_LIMIT_TRIES = 4 // sends of one request, the first included

/** [send], sent again after the pause a [RateLimited] asks, a few times; a longer pause is the caller's to decide. */
internal suspend fun <T> waitOutRateLimit(send: suspend () -> T): T {
    var tries = 1
    while (true) {
        try {
            return send()
        } catch (e: RateLimited) {
            if (tries >= MAX_RATE_LIMIT_TRIES || e.retryAfter > MAX_RETRY_AFTER_SECONDS) throw e
            delay(e.retryAfter * 1000)
            tries += 1
        }
    }
}
