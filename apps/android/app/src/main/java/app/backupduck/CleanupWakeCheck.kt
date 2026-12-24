package app.backupduck

/** One short-lived wake activity. The system can update display and keyguard
 * state in either order, even after a successful dismissal callback. */
internal class CleanupWakeCheck {
    enum class Step { WAIT, DISMISS, READY, STOP }
    private var stable = false
    private var requested = false
    private var attempts = 0

    fun check(interactive: Boolean, locked: Boolean, secure: Boolean, focused: Boolean): Step {
        if (secure && locked) return Step.STOP
        if (interactive && !locked) {
            if (stable) return Step.READY
            stable = true
            return Step.WAIT
        }
        stable = false
        if (!interactive || !focused || requested) return Step.WAIT
        // A window that just became visible may still be rejected by Android.
        if (attempts >= 2) return Step.STOP
        attempts++
        requested = true
        return Step.DISMISS
    }

    fun dismissError() { requested = false }
}

/** Recover a lock during automatic launch only. This runs before the first
 * Photos observation, so it cannot replay navigation or a confirmation. */
internal suspend fun openCleanupTarget(
    automatic: Boolean,
    ready: () -> Boolean,
    wake: suspend () -> Boolean,
    open: suspend () -> Unit,
): Boolean {
    open()
    if (automatic && !ready()) {
        if (!wake()) return false
        open()
    }
    // The caller still checks live screen state on every snapshot and click.
    return true
}
