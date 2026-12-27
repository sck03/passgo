import XCTest

final class NavigationLayoutTests: XCTestCase {
    func testNativeNavigationAndBuildIdentity() {
        let app = XCUIApplication()
        app.launch()
        let version = app.descendants(matching: .any)["build-version"].firstMatch
        XCTAssertTrue(version.waitForExistence(timeout: 10))
        if !version.isHittable { app.swipeUp() }
        XCTAssertTrue(version.isHittable)
        XCTAssertTrue(app.frame.contains(version.frame))
        for (index, title) in ["仪表盘", "代理", "配置", "工具"].enumerated() {
            let navigation = app.tabBars.buttons[title]
            XCTAssertTrue(navigation.waitForExistence(timeout: 5))
            navigation.tap()
            // SwiftUI's tab selection trait can lag behind the tap. Verify the
            // displayed destination instead of that trait.
            let page = app.descendants(matching: .any)["page-\(index)"].firstMatch
            let visible = XCTNSPredicateExpectation(
                predicate: NSPredicate(format: "exists == true AND hittable == true"),
                object: page
            )
            XCTAssertEqual(XCTWaiter.wait(for: [visible], timeout: 5), .completed)
        }
        app.terminate()
    }
}
