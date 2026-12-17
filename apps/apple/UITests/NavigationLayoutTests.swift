import XCTest

final class NavigationLayoutTests: XCTestCase {
    func testNativeNavigationAndBuildIdentity() {
        let app = XCUIApplication()
        app.launch()
        let version = app.descendants(matching: .any)["build-version"].firstMatch
        XCTAssertTrue(version.waitForExistence(timeout: 10))
        #if os(iOS)
        if !version.isHittable { app.swipeUp() }
        #else
        for delta: CGFloat in [-600, 600] where !version.isHittable {
            app.scrollViews.firstMatch.scroll(byDeltaX: 0, deltaY: delta)
        }
        #endif
        XCTAssertTrue(version.isHittable)
        #if os(macOS)
        XCTAssertTrue(app.windows.firstMatch.frame.contains(version.frame))
        #else
        XCTAssertTrue(app.frame.contains(version.frame))
        #endif
        for (index, title) in ["仪表盘", "代理", "配置", "工具"].enumerated() {
            #if os(macOS)
            let navigation = app.descendants(matching: .any)["navigation-\(index)"].firstMatch
            XCTAssertTrue(navigation.waitForExistence(timeout: 5))
            navigation.click()
            #else
            let navigation = app.tabBars.buttons[title]
            XCTAssertTrue(navigation.waitForExistence(timeout: 5))
            navigation.tap()
            XCTAssertTrue(navigation.isSelected)
            #endif
        }
        app.terminate()
    }
}
