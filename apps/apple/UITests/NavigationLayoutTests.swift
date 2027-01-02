import XCTest

final class NavigationLayoutTests: XCTestCase {
    func testNativeNavigationAndBuildIdentity() {
        let app = XCUIApplication()
        app.launch()
        defer { app.terminate() }
        let version = app.descendants(matching: .any)["build-version"].firstMatch
        XCTAssertTrue(version.waitForExistence(timeout: 10))
        if !version.isHittable { app.swipeUp() }
        XCTAssertTrue(version.isHittable)
        XCTAssertTrue(app.frame.contains(version.frame))

        // Only the tab is tapped. Disconnected clients legitimately disable
        // some actions, so verify the visible content of each destination.
        let destinations = [
            ("代理", "proxy-current-node"),
            ("配置", "subscription-update"),
            ("工具", "tools-category"),
            ("仪表盘", "build-version"),
        ]
        for (title, identifier) in destinations {
            let tab = app.tabBars.buttons[title]
            XCTAssertTrue(tab.waitForExistence(timeout: 5))
            XCTAssertTrue(tab.isHittable)
            tab.tap()
            let content = app.descendants(matching: .any)[identifier].firstMatch
            XCTAssertTrue(content.waitForExistence(timeout: 5), title)
            XCTAssertFalse(content.frame.isEmpty, title)
            XCTAssertTrue(app.frame.intersects(content.frame), title)
        }
    }
}
