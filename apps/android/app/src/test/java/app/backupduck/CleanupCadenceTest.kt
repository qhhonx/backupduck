package app.backupduck

import android.app.Application
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.assertFalse
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [29], application = Application::class)
class CleanupCadenceTest {
    @Test fun onlySuccessfulAutomaticVisitsExtendThePersistedInterval() {
        val app = RuntimeEnvironment.getApplication()
        val prefs = app.getSharedPreferences("photos_cleanup", 0)
        val minute = 60_000L
        fun finish(result: String, automatic: Boolean, minutes: Int) {
            val before = System.currentTimeMillis()
            PhotosCleanup(app).finishCooldown(result, automatic, null)
            val scheduledAt = prefs.getLong("next", 0) - minutes * minute
            assertTrue(scheduledAt in before..System.currentTimeMillis())
        }
        PhotosCleanup(app).recordCompletion(700_000_000L)
        finish("completed", true, 30)
        finish("return_home_failed", true, 15)
        finish("completed", false, 15)
        PhotosCleanup(app).recordNothingToFree()
        finish("nothing_to_free", true, 60)
        PhotosCleanup(app).recordCompletion(5L shl 30)
        finish("completed", true, 30)
        assertEquals(2L shl 30, PhotosCleanup(app).trigger(1L shl 30))
    }

    @Test fun largeTransferAndGalleryCopyCanTriggerAboveTheOrdinaryWatermark() {
        val app = RuntimeEnvironment.getApplication()
        val cleanup = PhotosCleanup(app)
        val reserve = 1L shl 30
        val required = 2395L * 1024 * 1024 + 256 * 1024
        val now = System.currentTimeMillis()
        fun due(free: Long = 3086L shl 20, transfer: Long = required, copy: Long = 0L,
                running: Boolean = false, at: Long = now) =
            cleanup.due(free, reserve, transfer, copy, running, at) { 25L shl 30 }

        assertFalse(due())
        cleanup.enabled = true
        assertFalse(due())
        cleanup.account = "fixture"
        assertTrue(due())
        assertFalse(due(running = true))
        assertFalse(due(transfer = 0))
        assertFalse(due(transfer = 26L shl 30))
        assertTrue(due(transfer = 0, copy = required))
        assertFalse(due(transfer = reserve, copy = reserve))
        assertTrue(due(free = reserve + required - 1))
        assertFalse(due(free = reserve + required))
        assertTrue(due(free = 2 * reserve - 1, transfer = 0))
        assertFalse(due(free = 2 * reserve, transfer = 0))
        cleanup.cooldown(CleanupCadence.BASE)
        assertFalse(due())
        assertTrue(due(at = now + 2 * CleanupCadence.BASE))
        cleanup.enabled = false
        assertFalse(due(at = now + 2 * CleanupCadence.BASE))
    }
}
