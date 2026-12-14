import XCTest
@testable import UnpeelNative

final class AppStateFileTests: XCTestCase {
    func testDecodesPinnedSessionsByProjectMap() throws {
        let raw = Data("""
        {
          "projects": [{ "id": "p1", "name": "Project", "path": "/tmp/project" }],
          "pinned_sessions": {
            "p1": [
              {
                "key": "session:s1",
                "project_id": "p1",
                "session_id": "s1",
                "pinned_at": 10
              }
            ]
          },
          "presets": []
        }
        """.utf8)

        let state = try JSONDecoder().decode(AppStateFile.self, from: raw)

        XCTAssertEqual(state.pinnedSessions["p1"]?.compactMap(\.sessionID), ["s1"])
    }

    func testDecodesLegacyFlatPinnedSessionsArray() throws {
        let raw = Data("""
        {
          "projects": [{ "id": "p1", "name": "Project", "path": "/tmp/project" }],
          "pinned_sessions": [
            {
              "key": "session:s1",
              "project_id": "p1",
              "session_id": "s1",
              "pinned_at": 10
            }
          ],
          "presets": []
        }
        """.utf8)

        let state = try JSONDecoder().decode(AppStateFile.self, from: raw)

        XCTAssertEqual(state.pinnedSessions["p1"]?.compactMap(\.sessionID), ["s1"])
    }

    func testDecodesGroupPinMarkerAdditively() throws {
        let raw = Data("""
        {
          "projects": [
            { "id": "p1", "name": "Project", "path": "/tmp/project" },
            {
              "id": "g1", "name": "Research", "path": "/tmp/project",
              "parent_project_id": "p1", "is_folder": true, "pinned_at": 42
            }
          ],
          "presets": []
        }
        """.utf8)

        let state = try JSONDecoder().decode(AppStateFile.self, from: raw)

        XCTAssertNil(state.projects[0].pinnedAt)
        XCTAssertEqual(state.projects[1].pinnedAt, 42)
    }

    @MainActor
    func testSidebarInactivePreviewDefaultsToFive() throws {
        let state = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("{ \"projects\": [], \"presets\": [] }".utf8)
        )
        let invalid = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("""
            {
              "projects": [],
              "presets": [],
              "sidebar_stopped_limit": 7
            }
            """.utf8)
        )

        XCTAssertEqual(UnpeelStore.resolvedSidebarStoppedLimit(state), 5)
        XCTAssertEqual(UnpeelStore.resolvedSidebarStoppedLimit(nil), 5)
        XCTAssertEqual(UnpeelStore.resolvedSidebarStoppedLimit(invalid), 5)
        XCTAssertEqual(UnpeelStore.resolvedSidebarStoppedLimit(
            try JSONDecoder().decode(
                AppStateFile.self,
                from: Data("""
                {
                  "projects": [],
                  "presets": [],
                  "sidebar_stopped_limit": 5
                }
                """.utf8)
            )
        ), 5)
    }

    func testDecodesMcpGrantsObjectAndLegacyStringForms() throws {
        let raw = Data("""
        {
          "projects": [{ "id": "p1", "name": "Project", "path": "/tmp/project" }],
          "presets": [],
          "mcp_orchestrators": {
            "legacy-global": "global",
            "legacy-project": "project",
            "reader": { "role": "read", "reach": "project" },
            "stale-writer": { "role": "write", "reach": "project" },
            "writer": { "role": "send", "reach": "project" },
            "manager": { "role": "manage", "reach": "project" }
          }
        }
        """.utf8)

        let state = try JSONDecoder().decode(AppStateFile.self, from: raw)
        let grants = state.mcpOrchestrators

        // Retired lineage-model grants (bare strings, `write`) stay inert.
        XCTAssertEqual(grants["legacy-global"], .default)
        XCTAssertEqual(grants["legacy-project"], .default)
        XCTAssertEqual(grants["stale-writer"]?.role, .read)
        // Agent access roles (reach is always project).
        XCTAssertEqual(grants["reader"]?.role, .read)
        XCTAssertEqual(grants["writer"]?.role, .write)
        XCTAssertEqual(grants["manager"]?.role, .manage)
    }

    /// Older Hosts wrote App approvals and panel presentations; the
    /// retired keys must not break decoding the rest of the file.
    func testRetiredAppKeysDecodeHarmlessly() throws {
        let raw = Data("""
        {
          "projects": [{ "id": "p1", "name": "Project", "path": "/tmp/project" }],
          "presets": [],
          "mcp_app_open_approvals": { "caller-1": ["unpeel.app.design"] },
          "app_presentations": { "version": 1, "instances": [], "presentations": [] }
        }
        """.utf8)

        let state = try JSONDecoder().decode(AppStateFile.self, from: raw)

        XCTAssertEqual(state.projects.map(\.id), ["p1"])
    }

    func testDecodesMcpDefaultAccessWithFallback() throws {
        let withDefault = Data("""
        {
          "projects": [{ "id": "p1", "name": "Project", "path": "/tmp/project" }],
          "presets": [],
          "mcp_default_access": { "role": "send", "reach": "project" }
        }
        """.utf8)
        let state = try JSONDecoder().decode(AppStateFile.self, from: withDefault)
        XCTAssertEqual(state.mcpDefaultAccess.role, .write)

        // Absent ⇒ the Read/project default.
        let withoutDefault = Data("""
        { "projects": [], "presets": [] }
        """.utf8)
        let fallback = try JSONDecoder().decode(AppStateFile.self, from: withoutDefault)
        XCTAssertEqual(fallback.mcpDefaultAccess, .default)
        XCTAssertEqual(fallback.mcpDefaultAccess.role, .read)
    }

    func testDecodesBrowserDefaultAccessWithFallback() throws {
        let raw = Data("""
        {
          "projects": [],
          "presets": [],
          "browser_default_access": "off"
        }
        """.utf8)
        let state = try JSONDecoder().decode(AppStateFile.self, from: raw)
        XCTAssertEqual(state.browserDefaultAccess, .off)

        // Absent ⇒ on (the shipped default; Settings Off is the master disable).
        let absent = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("{ \"projects\": [], \"presets\": [] }".utf8)
        )
        XCTAssertEqual(absent.browserDefaultAccess, .on)
    }

    func testDecodesBrowserScreenshotGalleryPreferenceWithFallback() throws {
        let disabled = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("""
            {
              "projects": [],
              "presets": [],
              "mcp_auto_add_browser_screenshots": false
            }
            """.utf8)
        )
        XCTAssertFalse(disabled.mcpAutoAddBrowserScreenshots)

        // Absent preserves the original behavior: screenshots appear in the gallery.
        let absent = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("{ \"projects\": [], \"presets\": [] }".utf8)
        )
        XCTAssertTrue(absent.mcpAutoAddBrowserScreenshots)
    }

    func testSessionTitleModeDefaultsToLiveFromAgent() throws {
        let absent = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("{ \"projects\": [], \"presets\": [] }".utf8)
        )
        XCTAssertEqual(absent.sessionTitleMode, .agent)

        let explicit = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("""
            {
              "projects": [],
              "presets": [],
              "session_title_mode": "first_prompt"
            }
            """.utf8)
        )
        XCTAssertEqual(explicit.sessionTitleMode, .firstPrompt)

        let unknown = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("""
            {
              "projects": [],
              "presets": [],
              "session_title_mode": "future_mode"
            }
            """.utf8)
        )
        XCTAssertEqual(unknown.sessionTitleMode, .agent)
    }

    func testDecodesTranscriptSettingsWithFallback() throws {
        let raw = Data("""
        {
          "projects": [],
          "presets": [],
          "transcript_settings": {
            "include_user": false,
            "include_reasoning": true,
            "include_tools": true,
            "max_entries": 50
          }
        }
        """.utf8)
        let state = try JSONDecoder().decode(AppStateFile.self, from: raw)
        XCTAssertFalse(state.transcriptSettings.includeUser)
        XCTAssertTrue(state.transcriptSettings.includeReasoning)
        XCTAssertTrue(state.transcriptSettings.includeTools)
        XCTAssertEqual(state.transcriptSettings.maxEntries, 50)
        // Unspecified fields keep their defaults.
        XCTAssertTrue(state.transcriptSettings.includeAssistant)
        XCTAssertTrue(state.transcriptSettings.includeFileChanges)

        // Absent ⇒ shipped defaults.
        let absent = try JSONDecoder().decode(
            AppStateFile.self,
            from: Data("{ \"projects\": [], \"presets\": [] }".utf8)
        )
        XCTAssertEqual(absent.transcriptSettings, TranscriptSettings())
    }

    func testAgentAccessRolesPersistAsTheRustSpellings() {
        XCTAssertEqual(McpRole.allCases.map(\.rawValue), ["read", "send", "manage"])
        XCTAssertEqual(McpRole.allCases.map(\.label), ["Read", "Write", "Create & remove"])
        XCTAssertEqual(McpRole.fromStateString(" Manage "), .manage)
        XCTAssertEqual(McpRole.fromStateString("orchestrator"), .read)
        XCTAssertEqual(McpRole.fromStateString(nil), .read)
    }
}
