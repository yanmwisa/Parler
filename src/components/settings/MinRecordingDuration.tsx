import React from "react";
import { useTranslation } from "react-i18next";
import { SettingContainer } from "../ui/SettingContainer";
import { Dropdown } from "../ui/Dropdown";
import { useSettings } from "../../hooks/useSettings";

const DURATION_OPTIONS = [0, 100, 200, 300, 500, 750, 1000];

interface MinRecordingDurationProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

export const MinRecordingDuration: React.FC<MinRecordingDurationProps> = ({
  descriptionMode = "tooltip",
  grouped = false,
}) => {
  const { t } = useTranslation();
  const { getSetting, updateSetting } = useSettings();

  const currentValue = getSetting("min_recording_duration_ms") ?? 300;

  const options = DURATION_OPTIONS.map((v) => ({
    value: String(v),
    label:
      v === 0
        ? "Off"
        : t("settings.minRecordingDuration.milliseconds", { value: v }),
  }));

  const handleSelect = async (value: string) => {
    await updateSetting("min_recording_duration_ms", Number(value));
  };

  return (
    <SettingContainer
      title={t("settings.minRecordingDuration.title")}
      description={t("settings.minRecordingDuration.description")}
      descriptionMode={descriptionMode}
      grouped={grouped}
    >
      <Dropdown
        options={options}
        selectedValue={String(currentValue)}
        onSelect={handleSelect}
      />
    </SettingContainer>
  );
};
