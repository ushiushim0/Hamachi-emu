package dev.hayate.android;

import android.app.Activity;
import android.app.Application;
import android.content.pm.ApplicationInfo;
import android.os.Bundle;

/** Debug builds only: the screen stays on while any of the app's screens is open, so that a test driven over adb
    does not end at the lock screen. Release builds keep it on only for a running Mac and an install. */
public final class App extends Application {
    @Override
    public void onCreate() {
        super.onCreate();
        if ((getApplicationInfo().flags & ApplicationInfo.FLAG_DEBUGGABLE) == 0) return;
        registerActivityLifecycleCallbacks(new ActivityLifecycleCallbacks() {
            // On the view, not the window: NewMacActivity clears the window's flag when an install ends.
            @Override public void onActivityResumed(Activity a) { a.getWindow().getDecorView().setKeepScreenOn(true); }
            @Override public void onActivityCreated(Activity a, Bundle b) { }
            @Override public void onActivityStarted(Activity a) { }
            @Override public void onActivityPaused(Activity a) { }
            @Override public void onActivityStopped(Activity a) { }
            @Override public void onActivitySaveInstanceState(Activity a, Bundle b) { }
            @Override public void onActivityDestroyed(Activity a) { }
        });
    }
}
