# Frontend boundaries

CLI and native UI share passgo-control. Snapshots carry instance, configuration generation and event sequence. Reconnect or sequence gaps require a new snapshot. Never return secrets or target addresses in a default snapshot. Preserve keyboard navigation, system text controls, DPI scaling, and tray/window lifecycle. Platform-specific code stays behind cfg gates. Do not claim Android/Apple/OpenWrt adapters exist until implemented and tested on those platforms.
