package org.passgo.app

import android.app.PendingIntent
import android.content.Intent
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService

/** A navigation shortcut only: the activity retains VPN permission and confirmed state. */
class ControlTileService : TileService() {
    override fun onStartListening() {
        super.onStartListening()
        qsTile?.apply {
            state=Tile.STATE_INACTIVE
            label="PassGo 控制"
            contentDescription="打开 PassGo 查看连接状态或配置 VPN"
            if(Build.VERSION.SDK_INT>=29) subtitle="打开连接控制"
            updateTile()
        }
    }
    @Suppress("DEPRECATION")
    override fun onClick() {
        super.onClick()
        unlockAndRun {
            val intent=Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            if(Build.VERSION.SDK_INT>=34) startActivityAndCollapse(PendingIntent.getActivity(this,0,intent,PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
            else startActivityAndCollapse(intent)
        }
    }
}
