import React from "react";
import { useTranslation } from "react-i18next";
import { ToggleSwitch } from "../ui/ToggleSwitch";
import { useSettings } from "../../hooks/useSettings";

interface PushToTalkProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

export const PushToTalk: React.FC<PushToTalkProps> = React.memo(
  ({ descriptionMode = "tooltip", grouped = false }) => {
    const { t } = useTranslation();
    const { getSetting, updateSetting, isUpdating } = useSettings();

    const pttEnabled = getSetting("push_to_talk") || false;

    const handleChange = async (enabled: boolean) => {
      await updateSetting("push_to_talk", enabled);
      // Mutually exclusive: disable double-tap when push-to-talk is on
      if (enabled) {
        await updateSetting("double_tap_to_record", false);
      }
    };

    return (
      <ToggleSwitch
        checked={pttEnabled}
        onChange={handleChange}
        isUpdating={isUpdating("push_to_talk")}
        label={t("settings.general.pushToTalk.label")}
        description={t("settings.general.pushToTalk.description")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      />
    );
  },
);
