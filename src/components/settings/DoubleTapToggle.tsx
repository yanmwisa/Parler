import React from "react";
import { useTranslation } from "react-i18next";
import { ToggleSwitch } from "../ui/ToggleSwitch";
import { useSettings } from "../../hooks/useSettings";

interface DoubleTapToggleProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

export const DoubleTapToggle: React.FC<DoubleTapToggleProps> = React.memo(
  ({ descriptionMode = "tooltip", grouped = false }) => {
    const { t } = useTranslation();
    const { getSetting, updateSetting, isUpdating } = useSettings();

    const enabled = getSetting("double_tap_to_record") || false;

    const handleChange = async (val: boolean) => {
      await updateSetting("double_tap_to_record", val);
      // Mutually exclusive: disable push-to-talk when double-tap is on
      if (val) {
        await updateSetting("push_to_talk", false);
      }
    };

    return (
      <ToggleSwitch
        checked={enabled}
        onChange={handleChange}
        isUpdating={isUpdating("double_tap_to_record")}
        label={t("settings.general.doubleTap.label")}
        description={t("settings.general.doubleTap.description")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      />
    );
  },
);
