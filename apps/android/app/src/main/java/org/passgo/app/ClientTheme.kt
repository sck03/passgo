package org.passgo.app

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

private val Light = lightColorScheme(
    primary = Color(0xFF4C60D4), onPrimary = Color.White,
    primaryContainer = Color(0xFFE1E7FF), onPrimaryContainer = Color(0xFF16234E),
    background = Color(0xFFF5F7FB), surface = Color.White,
    onSurface = Color(0xFF1E293B), surfaceVariant = Color(0xFFEEF1F8),
    onSurfaceVariant = Color(0xFF475569), outline = Color(0xFF77869B)
)
private val Dark = darkColorScheme(
    primary = Color(0xFFB1BDFF), onPrimary = Color(0xFF16234E),
    primaryContainer = Color(0xFF2C3669), onPrimaryContainer = Color(0xFFE1E7FF),
    background = Color(0xFF141820), surface = Color(0xFF1C222D),
    onSurface = Color(0xFFE6ECF5), surfaceVariant = Color(0xFF2B3444),
    onSurfaceVariant = Color(0xFFBFCCDF), outline = Color(0xFF93A1B7)
)
@Composable internal fun ClientTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) Dark else Light, content = content)
}
