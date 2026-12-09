import { t } from "../lib/i18n";
import type { NetworkConfig } from "../lib/types";

export function NetworkFields({
  value,
  onChange,
  global = false,
  hideModeLabel = false,
  systemOnly = false,
}: {
  value: NetworkConfig;
  onChange: (value: NetworkConfig) => void;
  global?: boolean;
  hideModeLabel?: boolean;
  systemOnly?: boolean;
}) {
  const select = (
    <select
      aria-label={hideModeLabel ? t("network.mode") : undefined}
      value={value.mode}
      onChange={(e) => onChange({ mode: e.target.value as NetworkConfig["mode"], proxyUrl: "" })}
    >
      {!global && (!systemOnly || value.mode === "inherit") && (
        <option value="inherit">{t("network.inherit")}</option>
      )}
      <option value="system">{t("common.system")}</option>
      {(!systemOnly || value.mode === "direct") && <option value="direct">{t("network.direct")}</option>}
      {(!systemOnly || value.mode === "custom") && <option value="custom">{t("network.custom")}</option>}
    </select>
  );
  return (
    <>
      {hideModeLabel ? (
        select
      ) : (
        <label>
          {t("network.mode")}
          {select}
        </label>
      )}
      {value.mode === "custom" && (
        <label>
          {t("network.proxyUrl")}
          <input
            value={value.proxyUrl}
            maxLength={512}
            placeholder="http://127.0.0.1:7890"
            autoComplete="off"
            onChange={(e) => onChange({ ...value, proxyUrl: e.target.value.trim() })}
          />
          <span className="settings-hint">{t("network.protocolHelp")}</span>
        </label>
      )}
      {value.mode === "system" && !systemOnly && <p className="settings-hint">{t("network.systemHelp")}</p>}
    </>
  );
}
