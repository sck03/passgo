package org.passgo.app

import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

@OptIn(ExperimentalTestApi::class)
class AdaptiveLayoutTest {
    @get:Rule val compose = createComposeRule()

    private fun home(width: Int, height: Int, scale: Float) {
        compose.setContent {
            DeviceConfigurationOverride(
                DeviceConfigurationOverride.ForcedSize(DpSize(width.dp, height.dp)) then
                    DeviceConfigurationOverride.FontScale(scale)
            ) {
                ClientTheme {
                    ClientScaffold(false, {}) { _, open ->
                        item {
                            Dashboard(null, "未连接", false, false, false, false, {}, open) {}
                        }
                    }
                }
            }
        }
        val button = compose.onNode(hasText("连接") and hasClickAction())
        button.assertIsDisplayed()
        val root = compose.onRoot().fetchSemanticsNode().boundsInRoot
        val bounds = button.fetchSemanticsNode().boundsInRoot
        assertTrue(bounds.width > 0 && bounds.height > 0 && bounds.left >= root.left && bounds.right <= root.right)
        compose.onNodeWithText("核心状态待核对").assertIsDisplayed()
        compose.onNodeWithText("活动连接", substring = true).performScrollTo().assertIsDisplayed()
        val tools = if (width / scale < 260) hasContentDescription("工具") else hasText("工具")
        compose.onNode(tools and hasClickAction()).performClick().assertIsSelected()
        compose.onNode(hasText("诊断") and hasClickAction()).assertIsDisplayed()
    }

    @Test fun narrowSplitWindowWithLargeType() = home(320, 640, 1.6f)
    @Test fun landscapeNavigationRailAndShortContent() = home(840, 390, 1f)
}
