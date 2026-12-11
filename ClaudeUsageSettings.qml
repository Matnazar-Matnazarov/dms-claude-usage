import QtQuick
import qs.Common
import qs.Modules.Plugins
import qs.Widgets

PluginSettings {
    id: root
    pluginId: "dmsClaudeUsage"

    SelectionSetting {
        settingKey: "pillMetric"
        label: "Shown in the bar"
        options: [
            { label: "Session (5 h)", value: "five_hour" },
            { label: "Week", value: "seven_day" },
            { label: "Both", value: "both" }
        ]
        defaultValue: "five_hour"
    }
    SliderSetting { settingKey: "refreshMinutes"; label: "Refresh every"; minimum: 1; maximum: 30; defaultValue: 5; unit: " min" }
    ToggleSetting { settingKey: "showCost"; label: "Show API-equivalent cost"; description: "What the same tokens would cost on the pay-as-you-go API. Prices from LiteLLM, refreshed daily."; defaultValue: true }
    StringSetting { settingKey: "helperPath"; label: "dms-claude-usage helper path"; placeholder: "~/.local/bin/dms-claude-usage"; defaultValue: "" }
}
