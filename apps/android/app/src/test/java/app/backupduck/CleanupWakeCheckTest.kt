package app.backupduck

import app.backupduck.CleanupWakeCheck.Step
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Test

class CleanupWakeCheckTest {
    @Test fun dismissalCanPrecedeScreenAndKeyguardUpdates() {
        val wake = CleanupWakeCheck()
        assertEquals(Step.WAIT, wake.check(false, false, false, false))
        assertEquals(Step.WAIT, wake.check(true, true, false, false))
        assertEquals(Step.DISMISS, wake.check(true, true, false, true))
        repeat(5) { assertEquals(Step.WAIT, wake.check(true, true, false, true)) }
        assertEquals(Step.WAIT, wake.check(true, false, false, true))
        assertEquals(Step.WAIT, wake.check(false, false, false, true))
        assertEquals(Step.WAIT, wake.check(true, false, false, true))
        assertEquals(Step.READY, wake.check(true, false, false, true))
    }

    @Test fun credentialLockNeverRequestsDismissal() {
        val wake = CleanupWakeCheck()
        assertEquals(Step.STOP, wake.check(false, true, true, false))
        assertEquals(Step.STOP, wake.check(true, true, true, true))
        assertEquals(Step.DISMISS, wake.check(true, true, false, true))
        assertEquals(Step.STOP, wake.check(true, true, true, true))
    }

    @Test fun transientSystemErrorAllowsOnlyOneRetry() {
        val wake = CleanupWakeCheck()
        repeat(2) {
            assertEquals(Step.DISMISS, wake.check(true, true, false, true))
            wake.dismissError()
        }
        assertEquals(Step.STOP, wake.check(true, true, false, true))
    }

    @Test fun onlyAutomaticLaunchRetriesAndOnlyOnce() = runBlocking {
        for (automatic in listOf(false, true)) {
            for (canWake in listOf(false, true)) {
                var opens = 0
                var wakes = 0
                val launched = openCleanupTarget(automatic, { false }, { wakes++; canWake }) { opens++ }
                assertEquals(!automatic || canWake, launched)
                assertEquals(if (automatic) 1 else 0, wakes)
                assertEquals(if (automatic && canWake) 2 else 1, opens)
            }
        }
        var opens = 0
        openCleanupTarget(true, { true }, { error("already awake") }) { opens++ }
        assertEquals(1, opens)
    }
}
