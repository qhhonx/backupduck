package app.backupduck

import android.accessibilityservice.AccessibilityService
import android.app.Instrumentation
import android.app.KeyguardManager
import android.content.ContextWrapper
import android.content.Intent
import android.os.PowerManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** Isolated package: changes only the non-secure screen state, never photos. */
internal fun Instrumentation.checkCleanupUnlock(): String = runBlocking {
    check(targetContext.packageName.endsWith(".validation"))
    val keyguard = targetContext.getSystemService(KeyguardManager::class.java)
    val power = targetContext.getSystemService(PowerManager::class.java)
    check(!keyguard.isKeyguardSecure) { "test_requires_non_secure_keyguard" }
    check(CleanupUnlock.needsManualUnlock(true, true))
    check(!CleanupUnlock.needsManualUnlock(true, false))
    check(!CleanupUnlock.needsManualUnlock(false, true))
    check(uiAutomation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_LOCK_SCREEN))
    check(withTimeoutOrNull(5_000) {
        while (power.isInteractive) delay(100)
        true
    } == true) { "test_device_did_not_sleep" }
    delay(500)
    val swipe = keyguard.isKeyguardLocked
    // Simulate a denied activity launch, then cancellation. The next request
    // must remain usable, with no late callback unlocking an abandoned request.
    val deniedLaunch = object : ContextWrapper(targetContext) {
        override fun startActivity(intent: Intent) = Unit
    }
    check(withTimeoutOrNull(300) { CleanupUnlock.ensureReady(deniedLaunch) } == null)
    check(!power.isInteractive && keyguard.isKeyguardLocked == swipe)
    check(CleanupUnlock.ensureReady(targetContext)) { "non_secure_unlock_failed" }
    check(power.isInteractive && !keyguard.isKeyguardLocked)
    // Simulate a lock between launch and the first sample without opening Photos.
    var opens = 0
    check(openCleanupTarget(true, { power.isInteractive && !keyguard.isKeyguardLocked },
        { CleanupUnlock.ensureReady(targetContext) }) {
        if (++opens == 1) {
            check(uiAutomation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_LOCK_SCREEN))
            check(withTimeoutOrNull(5_000) {
                while (power.isInteractive || (swipe && !keyguard.isKeyguardLocked)) delay(100)
                true
            } == true)
        }
    })
    check(opens == 2 && power.isInteractive && !keyguard.isKeyguardLocked)
    // Already unlocked is a no-op. Stale activity callbacks cannot complete a new request.
    withContext(Dispatchers.Main) { CleanupUnlock.complete("stale-request", false) }
    check(CleanupUnlock.ensureReady(targetContext))
    "PASS: secure-lock policy; cancelled/denied launch recovery; real screen-off non-secure unlock (swipe=$swipe); automatic launch relock recovery; already-unlocked path; no Google Photos actions"
}
