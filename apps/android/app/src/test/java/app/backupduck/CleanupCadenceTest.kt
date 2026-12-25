package app.backupduck

import android.app.Application
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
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
}
