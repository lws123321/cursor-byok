import { useCallback, useEffect, useState } from "react";
import {
  api,
  type ClientKind,
  type CursorDiagnostics,
  type DiagnosticCheck,
  type DiagnosticStatus,
} from "../../shared/api";
import { Button } from "../../shared/ui/Button";
import { Modal } from "../../shared/ui/Modal";
import { useMessage } from "../../shared/ui/message";
import styles from "./CursorDiagnosticsModal.module.scss";

function statusClass(status: DiagnosticStatus) {
  if (status === "pass") return styles.pass;
  if (status === "warn") return styles.warn;
  return styles.fail;
}

function statusLabel(status: DiagnosticStatus) {
  if (status === "pass") return t("正常");
  if (status === "warn") return t("提醒");
  return t("异常");
}

function overallText(status: DiagnosticStatus) {
  if (status === "pass") return t("接管链路全部正常，可以直接在 Cursor / Grok Build 中使用。");
  if (status === "warn") return t("存在未启用或提醒项，请查看下方分项说明。");
  return t("检测到接管异常，请根据下方失败项排查。");
}

function checkTitle(id: string) {
  switch (id) {
    case "ca": return t("本地 CA 证书");
    case "proxy": return t("本地 MITM 代理");
    case "settings": return t("客户端代理配置");
    case "loopback_tls": return t("代理闭环握手");
    case "outbound": return t("出站网络设置");
    default: return id;
  }
}

function checkMessage(check: DiagnosticCheck) {
  switch (check.code) {
    case "ca_ready": return t("本地 CA 有效且已被系统信任。");
    case "ca_untrusted": return t("本地 CA 已生成，但尚未安装到系统信任根证书。");
    case "ca_missing": return t("尚未初始化本地 CA 证书。");
    case "ca_invalid": return t("本地 CA 文件不完整或已损坏。");
    case "proxy_running": return t("本地代理正在监听并准备拦截流量。");
    case "proxy_stopped_disabled": return t("尚未开启接管，本地代理当前未启动。");
    case "proxy_stopped_enabled": return t("已开启接管但本地代理未在运行，请重新切换接管开关。");
    case "settings_applied": return t("客户端代理设置已生效。");
    case "settings_disabled": return t("尚未开启接管，未写入客户端代理设置。");
    case "settings_not_applied": return t("客户端配置文件中的代理设置未生效或被外部覆盖。");
    case "loopback_ok": return t("经本地代理完成 TLS 签发并成功命中本地路由。");
    case "loopback_skipped_ca": return t("CA 尚未就绪，跳过闭环握手测试。");
    case "loopback_skipped_proxy": return t("本地代理未启动，跳过闭环握手测试。");
    case "loopback_unexpected_response": return t("代理闭环请求返回了非预期响应。");
    case "loopback_failed": return t("经本地代理访问测试端点失败，请检查 CA 信任或端口。");
    case "outbound_default": return t("使用系统默认网络环境。");
    case "outbound_custom": return t("已配置自定义出站代理并通过语法校验。");
    case "outbound_invalid": return t("自定义出站代理配置无效，上游请求可能失败。");
    default: return check.code;
  }
}

function clientTitle(kind: ClientKind) {
  switch (kind) {
    case "desktop": return t("Cursor / Grok Build 桌面端");
    case "remote_server": return t("远程服务（.cursor-server）");
    case "grok_tui": return t("Grok TUI 终端（~/.grok）");
  }
}

export function CursorDiagnosticsModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const message = useMessage();
  const [loading, setLoading] = useState(false);
  const [data, setData] = useState<CursorDiagnostics | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setData(await api.diagnoseCursorHarness());
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (open) void run();
  }, [open, run]);

  const copyText = async (text: string) => {
    try {
      if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(text);
      else await api.copyCursorText(text);
      message(t("已复制到剪贴板"));
    } catch {
      try {
        await api.copyCursorText(text);
        message(t("已复制到剪贴板"));
      } catch (cause) {
        message(cause instanceof Error ? cause.message : String(cause));
      }
    }
  };

  const overallBanner = data ? <div className={`${styles.banner} ${statusClass(data.overall)}`}>
    <strong>{statusLabel(data.overall)}</strong>
    <span>{overallText(data.overall)}</span>
  </div> : undefined;

  return <Modal
    wide
    fullHeight
    open={open}
    title={t("接管自检与终端接入")}
    banner={overallBanner}
    busy={loading}
    closeLabel={t("关闭")}
    submitLabel={loading ? t("检测中…") : t("重新检测")}
    onClose={onClose}
    onSubmit={() => void run()}
  >
    <div className={styles.root}>
      {error && <div className={`${styles.banner} ${styles.fail}`}>{error}</div>}
      {!data && loading && <p className={styles.hint}>{t("正在执行端到端接管自检…")}</p>}
      {data && <>
        <section className={styles.section}>
          <h3>{t("分项检查")}</h3>
          <div className={styles.list}>
            {data.checks.map((check) => <div key={check.id} className={styles.item}>
              <div className={styles.itemHeader}>
                <div className={styles.itemTitle}>
                  <span className={`${styles.badge} ${statusClass(check.status)}`}>{statusLabel(check.status)}</span>
                  <strong>{checkTitle(check.id)}</strong>
                </div>
                {check.latency_ms !== null && <span className={styles.meta}>{check.latency_ms} ms</span>}
              </div>
              <p className={styles.description}>{checkMessage(check)}</p>
              {check.detail && <code className={styles.detail}>{check.detail}</code>}
            </div>)}
          </div>
        </section>

        <section className={styles.section}>
          <h3>{t("检测到的本机客户端")}</h3>
          <div className={styles.list}>
            {data.clients.map((client) => <div key={client.kind} className={styles.item}>
              <div className={styles.itemHeader}>
                <strong>{clientTitle(client.kind)}</strong>
                <div className={styles.clientTags}>
                  <span className={`${styles.badge} ${client.present ? styles.pass : styles.neutral}`}>
                    {client.present ? t("已检测到") : t("未检测到")}
                  </span>
                  {client.proxy_configured !== null && <span className={`${styles.badge} ${client.proxy_configured ? styles.pass : styles.warn}`}>
                    {client.proxy_configured ? t("代理已写入") : t("未写入代理")}
                  </span>}
                </div>
              </div>
              <code className={styles.detail}>{client.config_path}</code>
            </div>)}
          </div>
        </section>

        <section className={styles.section}>
          <h3>{t("Grok TUI / 终端接入引导")}</h3>
          <p className={styles.hint}>
            {t("终端版 TUI 不读取桌面端 settings.json，可在运行 grok 前设置以下环境变量以通过本地代理与 CA 接入：")}
          </p>
          <div className={styles.item}>
            <div className={styles.itemHeader}>
              <strong>{t("托管 CA 证书路径")}</strong>
              <Button size="small" onClick={() => void copyText(data.tui_guide.ca_cert_path)}>{t("复制")}</Button>
            </div>
            <code className={styles.detail}>{data.tui_guide.ca_cert_path}</code>
          </div>
          {data.tui_guide.powershell && <div className={styles.item}>
            <div className={styles.itemHeader}>
              <strong>PowerShell</strong>
              <Button size="small" onClick={() => void copyText(data.tui_guide.powershell!)}>{t("复制")}</Button>
            </div>
            <pre className={styles.command}>{data.tui_guide.powershell}</pre>
          </div>}
          {data.tui_guide.bash && <div className={styles.item}>
            <div className={styles.itemHeader}>
              <strong>Bash / Zsh</strong>
              <Button size="small" onClick={() => void copyText(data.tui_guide.bash!)}>{t("复制")}</Button>
            </div>
            <pre className={styles.command}>{data.tui_guide.bash}</pre>
          </div>}
          {!data.tui_guide.powershell && !data.tui_guide.bash && <p className={styles.hint}>
            {t("开启接管并启动本地代理后，将自动生成对应的终端环境变量命令。")}
          </p>}
        </section>
      </>}
    </div>
  </Modal>;
}
