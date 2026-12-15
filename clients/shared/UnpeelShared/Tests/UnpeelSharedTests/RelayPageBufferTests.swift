import Foundation
import Testing
@testable import UnpeelShared

struct RelayPageBufferTests {
    private func frame(_ offset: UInt64, _ text: String, id: String = "pane") -> RelayStreamPush {
        RelayStreamPush(stream: "session", subscriptionID: id, offset: offset, data: Data(text.utf8))
    }

    @Test func splitAndCoalescePreserveByteOffsets() {
        var buffer = RelayPageBuffer(id: "pane", offset: 20)
        #expect(buffer.append(frame(20, "åb")) == true)
        #expect(buffer.append(frame(23, "cdef")) == true)
        let first = buffer.take(limit: 3)
        #expect(first.page == Data("åb".utf8))
        #expect(first.credit == 3)
        #expect(buffer.offset == 23)
        #expect(buffer.append(frame(27, "g")) == true)
        let second = buffer.take(limit: 8)
        #expect(second.page == Data("cdefg".utf8))
        #expect(second.credit == 5)
        #expect(buffer.offset == 28)
        #expect(!buffer.ready)
    }

    @Test func idleFrameConsumesOneCreditWithoutAdvancing() {
        var buffer = RelayPageBuffer(id: "pane", offset: 5)
        #expect(buffer.append(frame(5, "")) == true)
        #expect(buffer.ready)
        let idle = buffer.take(limit: 100)
        #expect(idle.credit == 1)
        #expect(idle.page.isEmpty)
        #expect(buffer.offset == 5)
        #expect(!buffer.ready)
    }

    @Test func refuseStaleAndDiscontinuousFrames() {
        var buffer = RelayPageBuffer(id: "pane", offset: 2)
        #expect(buffer.append(frame(2, "stale", id: "previous")) == false)
        #expect(buffer.append(frame(1, "overlap")) == false)
        #expect(buffer.append(frame(3, "gap")) == false)
        #expect(buffer.append(RelayStreamPush(
            stream: "session", subscriptionID: "pane", offset: 2, data: nil, event: .ended
        )) == false)
        #expect(!buffer.ready)
        #expect(buffer.append(frame(2, "a")) == true)
        #expect(buffer.append(frame(2, "a")) == false)
        #expect(buffer.take(limit: 10).page == Data("a".utf8))
        var overflow = RelayPageBuffer(id: "pane", offset: .max)
        #expect(overflow.append(frame(.max, "a")) == false)
    }

    @Test func slowRendererCannotExceedWindow() {
        var buffer = RelayPageBuffer(id: "pane", offset: 0)
        let full = String(repeating: "x", count: RelayPageBuffer.window)
        #expect(buffer.append(frame(0, full)) == true)
        #expect(buffer.append(frame(UInt64(RelayPageBuffer.window), "y")) == false)
        #expect(buffer.take(limit: 1).credit == 1)
        #expect(buffer.append(frame(UInt64(RelayPageBuffer.window), "y")) == true)
    }
}
