package app.backupduck

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class CleanupCompletionTest {
    @Test fun smallReleasesAccumulateWithABoundedWaitAndLargeReleasesShortenIt() {
        val minute = 60_000L
        val first = CleanupCadence.next(15 * minute, 710_455_296L)
        assertEquals(30 * minute, first)
        val second = CleanupCadence.next(first, 1L shl 30)
        assertEquals(60 * minute, second)
        assertEquals(second, CleanupCadence.next(second, 0L))
        assertEquals(second, CleanupCadence.next(second, 2L shl 30))
        assertEquals(first, CleanupCadence.next(second, 4L shl 30))
        assertEquals(15 * minute, CleanupCadence.next(first, 5L shl 30))
        assertEquals(15 * minute, CleanupCadence.next(15 * minute, 8L shl 30))
        assertEquals(15 * minute, CleanupCadence.next(second, null))
    }

    @Test fun recordsOnlyARecognizedCompletionAmount() {
        assertEquals(2_300_000_000L, CleanupCompletion.bytes("You freed up 2.3 GB"))
        assertEquals(734_000_000L, CleanupCompletion.bytes("您已释放 734 MB"))
        assertNull(CleanupCompletion.bytes("Free up 2.3 GB"))
        assertNull(CleanupCompletion.bytes("You freed up 0 GB"))
        assertNull(CleanupCompletion.bytes("You freed up 2,3 GB"))
        assertNull(CleanupCompletion.bytes("You freed up 2.3 GB from account@example.com"))
    }
}
