import SwiftUI
import WidgetKit

/// WidgetKit extension entry point providing Impromptu's Dynamic Island and Lock Screen Live Activity.
@main
struct ImpromptuLiveActivityBundle: WidgetBundle {
    var body: some Widget {
        ImpromptuSwarmLiveActivity()
    }
}
