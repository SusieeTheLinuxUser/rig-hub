import QtQuick
import QtQuick.Layouts
import org.kde.plasma.plasmoid
import org.kde.plasma.components as PlasmaComponents
import org.kde.plasma.plasma5support as P5Support
import org.kde.kirigami as Kirigami

PlasmoidItem {
    id: root
    // { panel: "85%", rows: [[label, value], …] } written by Rig Hub; null while it isn't running
    property var status: null
    // pgrep first: the file outlives Rig Hub, and stale numbers would look live
    // same dir as Rig Hub's private_dir(): XDG_RUNTIME_DIR only when it's an absolute path to an
    // owner-only directory (the raise script in it is executed by KWin), else the 0700 cache folder.
    // find -H follows a symlinked runtime dir like Rust's fs::metadata does; a failed find rejects it too
    readonly property string poll: `d="\${XDG_RUNTIME_DIR:-}"; { [ "\${d#/}" != "$d" ] && [ -d "$d" ] && s="$(find -H \"$d\" -maxdepth 0 -perm /077 -print 2>/dev/null)" && [ -z "$s" ]; } || d="\${XDG_CACHE_HOME:-$HOME/.cache}/rig-hub"; pgrep -x rig-hub >/dev/null && cat "$d/rig-hub-status.json"`
    // a second launch just brings the running one to the front
    readonly property string open: `PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH" setsid -f rig-hub`

    toolTipMainText: "Rig Hub"
    toolTipSubText: status ? status.rows.map(r => `${r[0]}  ${r[1]}`).join("\n") : "Rig Hub isn't running"

    P5Support.DataSource {
        id: exec
        engine: "executable"
        onNewData: (source, data) => {
            disconnectSource(source)
            if (source !== root.poll)
                return
            try {
                const s = data.stdout ? JSON.parse(data.stdout) : null
                // only Rig Hub's own shape gets through: no "undefined" in the panel, no throwing tooltip
                root.status = s && Array.isArray(s.rows) ? {
                    panel: typeof s.panel === "string" ? s.panel : "",
                    rows: s.rows.filter(r => Array.isArray(r) && typeof r[0] === "string" && typeof r[1] === "string")
                } : null
            } catch (e) {
                root.status = null
            }
        }
    }

    Timer {
        interval: 5000
        running: true
        repeat: true
        triggeredOnStart: true
        onTriggered: exec.connectSource(root.poll)
    }

    compactRepresentation: MouseArea {
        Layout.minimumWidth: compact.implicitWidth
        onClicked: root.expanded = !root.expanded
        RowLayout {
            id: compact
            anchors.centerIn: parent
            spacing: Kirigami.Units.smallSpacing
            Kirigami.Icon {
                source: "audio-headset"
                Layout.preferredWidth: Kirigami.Units.iconSizes.small
                Layout.preferredHeight: Kirigami.Units.iconSizes.small
                opacity: root.status ? 1 : 0.5
            }
            PlasmaComponents.Label {
                visible: text !== ""
                text: root.status ? root.status.panel : ""
                textFormat: Text.PlainText // a device picks its own name
                font.bold: true
            }
        }
    }

    fullRepresentation: ColumnLayout {
        Layout.preferredWidth: Kirigami.Units.gridUnit * 16
        spacing: Kirigami.Units.smallSpacing

        Kirigami.Heading {
            level: 4
            text: "Rig Hub"
        }
        Repeater {
            model: root.status ? root.status.rows : []
            delegate: RowLayout {
                required property var modelData
                Layout.fillWidth: true
                PlasmaComponents.Label {
                    text: modelData[0]
                    textFormat: Text.PlainText // a device picks its own name
                    Layout.fillWidth: true
                }
                PlasmaComponents.Label {
                    text: modelData[1]
                    textFormat: Text.PlainText // a device picks its own name
                    font.bold: true
                }
            }
        }
        PlasmaComponents.Label {
            visible: !root.status
            text: "Rig Hub isn't running."
            opacity: 0.6
        }
        PlasmaComponents.Button {
            Layout.topMargin: Kirigami.Units.smallSpacing
            Layout.fillWidth: true
            icon.name: "window-new"
            text: root.status ? "Open Rig Hub" : "Start Rig Hub"
            onClicked: {
                exec.connectSource(root.open)
                root.expanded = false
            }
        }
        Item { Layout.fillHeight: true }
    }
}
