import QtQuick
import Quickshell
import Quickshell.Io
import qs.Common
import qs.Services
import qs.Widgets
import qs.Modules.Plugins
import qs.DCommon.Widgets

// Claude Code usage. All data comes from the `dms-claude-usage` helper (one JSON object);
// the helper caches the limits for 60 s and reads transcripts incrementally, so a
// refresh costs a few milliseconds.
PluginComponent {
    id: root

    readonly property string helper: pluginData.helperPath || (Quickshell.env("HOME") + "/.local/bin/dms-claude-usage")
    readonly property int intervalMin: pluginData.refreshMinutes ?? 5
    readonly property string pillMetric: pluginData.pillMetric || "five_hour"   // five_hour | seven_day | both
    readonly property bool showCost: pluginData.showCost ?? true

    property var data: null
    property bool loading: false
    property bool missing: false
    property real nowSec: Date.now() / 1000

    readonly property var limits: data?.limits ?? []
    function limit(key) { return limits.find(l => l.key === key) ?? null; }
    readonly property var session: limit("five_hour")
    readonly property var week: limit("seven_day")
    readonly property var pillLimit: pillMetric === "seven_day" ? week : session

    function levelColor(used) {
        return used >= 90 ? Theme.error : used >= 70 ? Theme.warning : Theme.primary;
    }
    function fmtTokens(n) {
        if (n >= 1e9) return (n / 1e9).toFixed(2) + "B";
        if (n >= 1e6) return (n / 1e6).toFixed(1) + "M";
        if (n >= 1e3) return (n / 1e3).toFixed(0) + "K";
        return String(n);
    }
    function fmtCost(c) { return "$" + (c >= 100 ? c.toFixed(0) : c.toFixed(2)); }
    function fmtDuration(sec) {
        sec = Math.max(0, Math.round(sec));
        const d = Math.floor(sec / 86400), h = Math.floor(sec % 86400 / 3600), m = Math.floor(sec % 3600 / 60);
        if (d > 0) return d + "d " + h + "h";
        if (h > 0) return h + "h " + m + "m";
        return m + "m";
    }
    function windowSec(key) { return key === "five_hour" ? 5 * 3600 : 7 * 86400; }
    // Where usage is heading: compares the share used with the share of the window elapsed.
    function pace(l) {
        if (!l || !l.resets) return "";
        const win = windowSec(l.key);
        const left = l.resets - nowSec;
        const elapsed = win - left;
        if (elapsed < win * 0.05 || l.used <= 0) return "";
        const rate = l.used / elapsed;              // % per second
        const toFull = (100 - l.used) / rate;
        if (l.used >= 100) return "Limit reached";
        if (toFull < left) return "At this pace: limit in " + fmtDuration(toFull);
        return "On track";
    }
    function modelName(m) {
        // "claude-opus-5-5-20261101[1m]" reads as "Opus 5.5": drop the date and the context suffix.
        return m.replace(/\[.*$/, "").replace(/-\d{8}$/, "").replace(/^claude-/, "").replace(/-(\d+)-(\d+)$/, " $1.$2").replace(/-(\d+)$/, " $1").replace(/^./, c => c.toUpperCase());
    }

    function refresh() {
        if (proc.running) return;
        loading = true;
        proc.running = true;
    }
    Process {
        id: proc
        command: [root.helper]
        stdout: StdioCollector {
            onStreamFinished: {
                try { root.data = JSON.parse(text); } catch (e) {}
                root.loading = false;
            }
        }
        onExited: code => { if (code !== 0) root.loading = false; }
        // A missing program reports no exit, only that it is not running.
        property bool launched: false
        onStarted: launched = true
        onRunningChanged: {
            if (running) return;
            if (!launched) {
                root.loading = false;
                root.missing = true;
            }
            launched = false;
        }
    }
    Timer {
        interval: Math.max(1, root.intervalMin) * 60000
        running: true
        repeat: true
        triggeredOnStart: true
        onTriggered: root.refresh()
    }
    Timer {
        interval: 30000
        running: true
        repeat: true
        onTriggered: root.nowSec = Date.now() / 1000
    }

    popoutWidth: 420

    // ── Bar ──
    component Ring: Item {
        property var lim: null
        width: Theme.barIconSize(root.barThickness, -2)
        height: width
        DRingGauge {
            anchors.fill: parent
            value: (parent.lim?.used ?? 0) / 100
            strokeWidth: 3
            ringColor: root.levelColor(parent.lim?.used ?? 0)
        }
    }
    component Pill: Row {
        spacing: Theme.spacingXS
        Ring { lim: root.pillLimit; anchors.verticalCenter: parent.verticalCenter }
        StyledText {
            text: root.pillMetric === "both"
                  ? Math.round(root.session?.used ?? 0) + "·" + Math.round(root.week?.used ?? 0) + "%"
                  : root.pillLimit ? Math.round(root.pillLimit.used) + "%" : "–"
            font.pixelSize: Theme.barTextSize(root.barThickness, root.barConfig?.fontScale)
            font.features: { "tnum": 1 }
            color: root.data?.error && !root.limits.length ? Theme.surfaceVariantText : Theme.surfaceText
            anchors.verticalCenter: parent.verticalCenter
        }
    }
    horizontalBarPill: Component { Pill {} }
    verticalBarPill: Component {
        Column {
            spacing: 2
            Ring { lim: root.pillLimit; anchors.horizontalCenter: parent.horizontalCenter }
            StyledText {
                anchors.horizontalCenter: parent.horizontalCenter
                text: root.pillLimit ? Math.round(root.pillLimit.used) : "–"
                font.pixelSize: Theme.fontSizeSmall
                font.features: { "tnum": 1 }
                color: Theme.surfaceText
            }
        }
    }

    // ── Popout ──
    component Section: StyledRect {
        default property alias content: body.data
        property string title: ""
        width: parent.width
        height: body.implicitHeight + Theme.spacingM * 2 + (title ? head.height + Theme.spacingS : 0)
        radius: Theme.cornerRadius
        color: Theme.surfaceContainerHigh
        StyledText {
            id: head
            visible: parent.title !== ""
            x: Theme.spacingM; y: Theme.spacingM
            text: parent.title
            font.pixelSize: Theme.fontSizeSmall
            font.weight: Font.Medium
            color: Theme.surfaceVariantText
        }
        Column {
            id: body
            x: Theme.spacingM
            y: Theme.spacingM + (parent.title ? head.height + Theme.spacingS : 0)
            width: parent.width - Theme.spacingM * 2
            spacing: Theme.spacingM
        }
    }

    popoutContent: Component {
        PopoutComponent {
            headerText: "Claude"
            detailsText: {
                const plan = root.data?.plan ? root.data.plan.charAt(0).toUpperCase() + root.data.plan.slice(1) + " plan" : "";
                if (root.missing) return "dms-claude-usage is not installed: run install.sh";
                const note = root.data?.stale ? " · " + root.data.stale : root.data?.error ? " · " + root.data.error : "";
                return plan + note;
            }
            showCloseButton: false
            onVisibleChanged: if (visible && (!root.data || root.nowSec - root.data.updated > 60)) root.refresh()

            Column {
                width: parent.width
                spacing: Theme.spacingS

                // Plan limits
                Section {
                    visible: root.limits.length > 0
                    Repeater {
                        model: root.limits
                        delegate: Column {
                            required property var modelData
                            width: parent.width
                            spacing: 4
                            Row {
                                width: parent.width
                                StyledText { width: parent.width * 0.5; text: modelData.label; font.weight: Font.Medium; color: Theme.surfaceText }
                                StyledText {
                                    width: parent.width * 0.5
                                    horizontalAlignment: Text.AlignRight
                                    text: Math.round(modelData.used) + "%"
                                    font.pixelSize: Theme.fontSizeLarge
                                    font.weight: Font.DemiBold
                                    font.features: { "tnum": 1 }
                                    color: root.levelColor(modelData.used)
                                }
                            }
                            Rectangle {
                                width: parent.width; height: 8; radius: 4
                                color: Theme.withAlpha(Theme.surfaceVariantText, 0.15)
                                Rectangle {
                                    width: parent.width * Math.min(1, modelData.used / 100); height: parent.height; radius: 4
                                    color: root.levelColor(modelData.used)
                                    Behavior on width { NumberAnimation { duration: Theme.shortDuration; easing.type: Easing.OutCubic } }
                                }
                                // Where usage "should" be if spread evenly over the window.
                                Rectangle {
                                    readonly property real frac: modelData.resets ? Math.min(1, Math.max(0, 1 - (modelData.resets - root.nowSec) / root.windowSec(modelData.key))) : 0
                                    visible: frac > 0
                                    x: parent.width * frac - 1
                                    width: 2; height: parent.height + 4; y: -2
                                    color: Theme.surfaceText
                                    opacity: 0.5
                                }
                            }
                            Row {
                                width: parent.width
                                StyledText {
                                    width: parent.width * 0.55
                                    text: root.pace(modelData)
                                    font.pixelSize: Theme.fontSizeSmall
                                    color: text.indexOf("limit in") >= 0 || text === "Limit reached" ? Theme.warning : Theme.surfaceVariantText
                                }
                                StyledText {
                                    width: parent.width * 0.45
                                    horizontalAlignment: Text.AlignRight
                                    text: modelData.resets ? "Resets in " + root.fmtDuration(modelData.resets - root.nowSec) : ""
                                    font.pixelSize: Theme.fontSizeSmall
                                    color: Theme.surfaceVariantText
                                }
                            }
                        }
                    }
                }

                // Totals
                Section {
                    visible: !!root.data
                    title: root.showCost && root.data?.priced ? "Tokens · API-equivalent cost" : "Tokens"
                    Row {
                        width: parent.width
                        Repeater {
                            model: [["Today", "today"], ["This week", "week"], ["This month", "month"]]
                            delegate: Column {
                                required property var modelData
                                width: parent.width / 3
                                spacing: 2
                                StyledText { text: modelData[0]; font.pixelSize: Theme.fontSizeSmall; color: Theme.surfaceVariantText }
                                StyledText {
                                    text: root.fmtTokens(root.data?.[modelData[1]]?.tokens ?? 0)
                                    font.pixelSize: Theme.fontSizeLarge
                                    font.weight: Font.DemiBold
                                    font.features: { "tnum": 1 }
                                    color: Theme.surfaceText
                                }
                                StyledText {
                                    visible: root.showCost && !!root.data?.priced
                                    text: root.fmtCost(root.data?.[modelData[1]]?.cost ?? 0)
                                    font.pixelSize: Theme.fontSizeSmall
                                    font.features: { "tnum": 1 }
                                    color: Theme.surfaceVariantText
                                }
                            }
                        }
                    }

                    // Last 14 days
                    Item {
                        id: chart
                        width: parent.width
                        height: 64
                        readonly property var days: root.data?.daily ?? []
                        readonly property real peak: Math.max(1, ...days.map(d => d.tokens))
                        DTooltipV2 { id: dayTip }
                        Row {
                            anchors.fill: parent
                            spacing: 3
                            Repeater {
                                model: chart.days
                                delegate: Item {
                                    required property var modelData
                                    required property int index
                                    width: (chart.width - 3 * (chart.days.length - 1)) / Math.max(1, chart.days.length)
                                    height: chart.height
                                    Rectangle {
                                        anchors.bottom: parent.bottom
                                        width: parent.width
                                        height: Math.max(2, (parent.height - 4) * modelData.tokens / chart.peak)
                                        radius: 3
                                        color: index === chart.days.length - 1 ? Theme.primary : Theme.withAlpha(Theme.primary, hover.containsMouse ? 0.8 : 0.45)
                                    }
                                    MouseArea {
                                        id: hover
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        onEntered: dayTip.show(modelData.date + " · " + root.fmtTokens(modelData.tokens) + (root.showCost && root.data?.priced ? " · " + root.fmtCost(modelData.cost) : ""), parent, 0, 0, "top")
                                        onExited: dayTip.hide()
                                    }
                                }
                            }
                        }
                    }
                }

                // Models this month
                Section {
                    visible: (root.data?.models ?? []).length > 0
                    title: "Models this month"
                    Repeater {
                        model: (root.data?.models ?? []).filter(m => m.tokens > 0).slice(0, 5)
                        delegate: Row {
                            required property var modelData
                            width: parent.width
                            StyledText { width: parent.width * 0.5; text: root.modelName(modelData.model); color: Theme.surfaceText; elide: Text.ElideRight }
                            StyledText { width: parent.width * 0.25; horizontalAlignment: Text.AlignRight; text: root.fmtTokens(modelData.tokens); font.features: { "tnum": 1 }; color: Theme.surfaceText }
                            StyledText { width: parent.width * 0.25; horizontalAlignment: Text.AlignRight; visible: root.showCost && !!root.data?.priced; text: root.fmtCost(modelData.cost); font.features: { "tnum": 1 }; color: Theme.surfaceVariantText }
                        }
                    }
                }

                StyledText {
                    width: parent.width
                    horizontalAlignment: Text.AlignRight
                    text: root.loading ? "Updating…" : root.data ? "Updated " + root.fmtDuration(root.nowSec - root.data.updated) + " ago" : ""
                    font.pixelSize: Theme.fontSizeSmall
                    color: Theme.surfaceVariantText
                }
            }
        }
    }
}
