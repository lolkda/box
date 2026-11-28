import type { InitializationTaskComponent } from "../api/types";
import { Badge, type BadgeTone } from "./ui/badge";

const states: Record<string, { label: string; tone: BadgeTone }> = {
  pending: { label: "等待", tone: "neutral" },
  running: { label: "进行中", tone: "info" },
  success: { label: "已安装", tone: "success" },
  skipped: { label: "已复用", tone: "success" },
  failed: { label: "失败", tone: "danger" },
  canceled: { label: "已取消", tone: "neutral" },
  interrupted: { label: "已中断", tone: "warning" },
};
const phases: Record<string, string> = {
  preparing: "准备", downloading: "下载", verifying: "检查", installing: "发布正式文件", canceling: "安全取消", done: "结束",
};

export function TaskComponents({ components }: { components: InitializationTaskComponent[] }) {
  return (
    <div className="divide-y divide-border rounded-xl border border-border" aria-label="初始化逐项结果">
      {components.map((component) => {
        const meta = states[component.state] || { label: "未知", tone: "neutral" as const };
        return (
          <div key={component.id} className="px-3 py-3">
            <div className="flex items-center justify-between gap-3">
              <p className="text-xs font-medium">{component.label}</p>
              <Badge tone={meta.tone}>{meta.label}</Badge>
            </div>
            {component.state === "running" ? <p className="mt-1 text-[11px] text-fg-muted">{phases[component.phase] || component.phase}</p> : null}
            {component.message ? <p className="mt-1 whitespace-pre-wrap break-all text-[11px] leading-5 text-fg-muted">{component.message}</p> : null}
          </div>
        );
      })}
    </div>
  );
}
