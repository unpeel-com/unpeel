import XCTest

@testable import UnpeelIOS

final class BrowserStageZoomTests: XCTestCase {
    private let view = CGSize(width: 400, height: 300)

    func testUnzoomedIsIdentityAtOneX() {
        let zoom = BrowserStageZoom()
        XCTAssertEqual(zoom.unzoomed(CGPoint(x: 37, y: 250), in: view), CGPoint(x: 37, y: 250))
    }

    func testPinchKeepsTheContentUnderTheFingers() {
        let anchor = CGPoint(x: 300, y: 60)
        let zoomed = BrowserStageZoom().zoomed(by: 2, around: anchor, in: view)
        XCTAssertEqual(zoomed.scale, 2)
        let under = zoomed.unzoomed(anchor, in: view)
        XCTAssertEqual(under.x, anchor.x, accuracy: 0.001)
        XCTAssertEqual(under.y, anchor.y, accuracy: 0.001)
        // A second pinch from there keeps the same content under the anchor.
        let again = zoomed.zoomed(by: 1.5, around: anchor, in: view)
        XCTAssertEqual(again.scale, 3)
        XCTAssertEqual(again.unzoomed(anchor, in: view).x, anchor.x, accuracy: 0.001)
    }

    func testZoomIsBoundedAndPanNeverLeavesTheStage() {
        let tiny = BrowserStageZoom().zoomed(by: 0.2, around: .zero, in: view)
        XCTAssertEqual(tiny, BrowserStageZoom())
        let huge = BrowserStageZoom().zoomed(by: 50, around: .zero, in: view)
        XCTAssertEqual(huge.scale, BrowserStageZoom.maxScale)
        let flung = BrowserStageZoom(scale: 2).panned(by: CGSize(width: 10_000, height: -10_000), in: view)
        XCTAssertEqual(flung.pan, CGSize(width: 200, height: -150))
        // At the pan limit the stage's corner shows the page's corner.
        XCTAssertEqual(flung.unzoomed(.zero, in: view), CGPoint(x: 0, y: 150))
    }
}
