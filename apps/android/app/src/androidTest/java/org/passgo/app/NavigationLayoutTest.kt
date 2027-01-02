package org.passgo.app

import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class NavigationLayoutTest {
    @get:Rule val compose = createAndroidComposeRule<MainActivity>()

    @Test fun filterAndPageSurviveActivityRecreation() {
        compose.onNodeWithText("活动连接", substring = true).performScrollTo().performClick()
        compose.onNode(hasSetTextAction()).performScrollTo().performClick().performTextInput("vlan-guest")
        compose.activityRule.scenario.recreate()
        compose.onNode(hasSetTextAction()).performScrollTo().assertIsDisplayed().assertTextContains("vlan-guest")
        compose.onNodeWithContentDescription("返回").performClick()
        compose.onNodeWithText("客户端 v${BuildConfig.VERSION_NAME}").performScrollTo().assertIsDisplayed()
    }

    @Test fun nativeNavigationAndBuildIdentityRemainAccessible() {
        val version = compose.onNodeWithText("客户端 v${BuildConfig.VERSION_NAME}")
        version.performScrollTo().assertIsDisplayed()
        val bounds = version.fetchSemanticsNode().boundsInRoot
        val root = compose.onRoot().fetchSemanticsNode().boundsInRoot
        assertTrue("Version lies outside the usable window", bounds.left >= root.left && bounds.right <= root.right)
        for (title in listOf("代理", "配置", "工具", "仪表盘")) {
            compose.onNode(hasText(title) and hasClickAction()).performClick().assertIsSelected()
        }
        compose.onNodeWithText("活动连接", substring = true).performScrollTo().performClick()
        compose.onNodeWithContentDescription("返回").assertIsDisplayed().performClick()
        version.performScrollTo().assertIsDisplayed()
    }
}
