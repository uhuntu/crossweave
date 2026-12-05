import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui

BarWidget {
  id: root
  moduleName: "hunt.crossweave"
  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  property bool popupOpen: false
  property bool loading: false
  property bool hasError: false
  property int totalSessions: 0
  property var recentSessions: []

  readonly property string scriptPath: String(Qt.resolvedUrl("fetch_sessions.py")).replace(/^file:\/\//, "")

  function close() {
    popupOpen = false
  }

  function refresh() {
    if (fetchProc.running)
      return
    loading = true
    fetchProc.running = true
  }

  function resumeSession(tool, sessionId) {
    var safeTool = String(tool || "").trim()
    var safeId = String(sessionId || "").trim()
    if (!/^[a-z0-9_-]{1,24}$/.test(safeTool))
      return
    if (!/^[A-Za-z0-9_.:-]{1,64}$/.test(safeId))
      return
    root.close()
    Quickshell.execDetached(["xdg-terminal-exec", "cw", "resume", safeTool, safeId])
  }

  component PlainText: Text {
    textFormat: Text.PlainText
    color: Commons.Color.popups.text
    font.family: Style.font.family
    font.pixelSize: Style.font.body
  }

  Translations {
    id: strings
    directory: Qt.resolvedUrl("i18n")
  }

  Process {
    id: fetchProc
    command: ["python3", root.scriptPath]
    stdout: StdioCollector {
      id: fetchStdout
      waitForEnd: true
      onStreamFinished: {
        root.loading = false
        try {
          var parsed = JSON.parse(text)
          if (parsed && parsed.ok === true && Array.isArray(parsed.sessions)) {
            root.hasError = false
            root.totalSessions = Math.max(0, Number(parsed.total) || 0)
            root.recentSessions = parsed.sessions.slice(0, 7)
          } else {
            root.hasError = true
          }
        } catch (e) {
          root.hasError = true
        }
      }
    }
    onExited: function(exitCode) {
      if (exitCode !== 0) {
        root.loading = false
        root.hasError = true
      }
    }
  }

  Timer {
    interval: 60000
    running: true
    repeat: true
    triggeredOnStart: true
    onTriggered: root.refresh()
  }

  WidgetButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    text: root.totalSessions > 0 ? ("󰽘 " + Commons.I18n.formatNumber(root.totalSessions)) : "󰽘"
    tooltipText: strings.t("tooltip")
    onPressed: function(mouseButton) {
      if (mouseButton === Qt.RightButton) {
        root.refresh()
      } else {
        root.popupOpen = !root.popupOpen
        if (root.popupOpen)
          root.refresh()
      }
    }
  }

  PopupCard {
    id: popup
    anchorItem: root
    bar: root.bar
    owner: root
    open: root.popupOpen
    contentWidth: popup.fittedContentWidth(Style.space(340))
    contentHeight: popup.fittedContentHeight(column.implicitHeight)

    Column {
      id: column
      width: parent.width
      spacing: Style.space(8)

      Item {
        width: parent.width
        height: headerText.implicitHeight

        Column {
          id: headerText
          anchors.left: parent.left
          anchors.right: refreshBtn.left
          anchors.rightMargin: Style.space(8)
          spacing: Style.space(2)

          PlainText {
            text: strings.t("title")
            font.pixelSize: Style.font.subtitle
            font.bold: true
          }

          PlainText {
            text: strings.tn("sessions.count", root.totalSessions).arg(Commons.I18n.formatNumber(root.totalSessions))
            font.pixelSize: Style.font.bodySmall
            color: Commons.Color.muted
          }
        }

        Rectangle {
          id: refreshBtn
          anchors.right: parent.right
          anchors.verticalCenter: parent.verticalCenter
          width: Style.space(28)
          height: Style.space(28)
          radius: Style.space(6)
          color: refreshMouse.containsMouse
            ? Qt.rgba(Commons.Color.popups.text.r, Commons.Color.popups.text.g, Commons.Color.popups.text.b, 0.12)
            : "transparent"

          Behavior on color {
            ColorAnimation {
              duration: Style.duration(120)
              easing.type: Easing.OutCubic
            }
          }

          PlainText {
            anchors.centerIn: parent
            text: "󰑐"
            font.pixelSize: Style.font.subtitle
            opacity: root.loading ? 0.45 : 1.0
          }

          MouseArea {
            id: refreshMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: root.refresh()
          }
        }
      }

      Rectangle {
        width: parent.width
        height: 1
        color: Commons.Color.popups.border
        opacity: 0.25
      }

      PlainText {
        visible: root.loading && root.recentSessions.length === 0
        width: parent.width
        text: strings.t("sessions.loading")
        color: Commons.Color.muted
      }

      PlainText {
        visible: !root.loading && root.hasError && root.recentSessions.length === 0
        width: parent.width
        text: strings.t("sessions.error")
        color: Commons.Color.urgent
      }

      PlainText {
        visible: !root.loading && !root.hasError && root.recentSessions.length === 0
        width: parent.width
        text: strings.t("sessions.empty")
        color: Commons.Color.muted
      }

      Column {
        width: parent.width
        spacing: Style.space(5)
        visible: root.recentSessions.length > 0

        Repeater {
          model: root.recentSessions

          delegate: Rectangle {
            required property var modelData
            width: parent ? parent.width : 0
            height: rowColumn.implicitHeight + Style.space(12)
            radius: Style.space(6)
            color: rowMouse.containsMouse
              ? Qt.rgba(Commons.Color.popups.text.r, Commons.Color.popups.text.g, Commons.Color.popups.text.b, 0.10)
              : Qt.rgba(Commons.Color.popups.text.r, Commons.Color.popups.text.g, Commons.Color.popups.text.b, 0.04)

            Behavior on color {
              ColorAnimation {
                duration: Style.duration(120)
                easing.type: Easing.OutCubic
              }
            }

            Column {
              id: rowColumn
              anchors.left: parent.left
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              anchors.margins: Style.space(8)
              spacing: Style.space(2)

              Item {
                width: parent.width
                height: toolLabel.implicitHeight

                PlainText {
                  id: toolLabel
                  anchors.left: parent.left
                  text: String(modelData.tool || "")
                  font.pixelSize: Style.font.bodySmall
                  font.bold: true
                  color: Commons.Color.accent
                }

                PlainText {
                  anchors.right: parent.right
                  text: String(modelData.when || "")
                  font.pixelSize: Style.font.bodySmall
                  color: Commons.Color.muted
                }
              }

              PlainText {
                width: parent.width
                text: String(modelData.title || "")
                font.pixelSize: Style.font.body
                elide: Text.ElideRight
              }

              PlainText {
                visible: String(modelData.cwd || "").length > 0
                width: parent.width
                text: String(modelData.cwd || "")
                font.pixelSize: Style.font.bodySmall
                color: Commons.Color.muted
                elide: Text.ElideMiddle
              }
            }

            MouseArea {
              id: rowMouse
              anchors.fill: parent
              hoverEnabled: true
              cursorShape: Qt.PointingHandCursor
              onClicked: root.resumeSession(modelData.tool, modelData.id)
            }
          }
        }
      }

      PlainText {
        visible: root.recentSessions.length > 0
        width: parent.width
        text: strings.t("action.resumeHint")
        font.pixelSize: Style.font.bodySmall
        color: Commons.Color.muted
      }
    }
  }
}
