package io.github.billsecond.mailcraft

import com.google.androidgamesdk.GameActivity

class MainActivity : GameActivity() {
    companion object {
        init {
            System.loadLibrary("mailcraft_android")
        }
    }
}
