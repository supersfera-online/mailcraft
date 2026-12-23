package io.github.billsecond.mailcraft

import android.os.Bundle
import android.system.Os
import com.google.androidgamesdk.GameActivity

class MainActivity : GameActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        // Provide app-private internal storage path before native `android_main` starts.
        // External/shared storage is never used.
        Os.setenv("MAILCRAFT_ANDROID_DATA_DIR", filesDir.absolutePath, true)
        super.onCreate(savedInstanceState)
    }

    companion object {
        init {
            System.loadLibrary("mailcraft_android")
        }
    }
}
