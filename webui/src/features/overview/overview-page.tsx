import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "react-router-dom";
import {
  Activity,
  ArrowUpRight,
  Gauge,
  Layers3,
  ListTree,
  Play,
  RefreshCcw,
  RotateCw,
  Square,
  RadioTower,
} from "lucide-react";
import { api, ApiError } from "../../api/client";
import type { ServiceAction, StatusData } from "../../api/types";
import { queryKeys, useInitializationQuery, useStatusQuery } from "../../api/queries";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { Card } from "../../components/ui/card";
import { ErrorState } from "../../components/ui/error-state";
import { PageSkeleton } from "../../components/ui/skeleton";
import { PageTitle } from "../../components/ui/page-title";
import { useToast } from "../../components/ui/toast";
import { cn, getErrorMessage } from "../../lib/utils";

const actionLabels: Record<ServiceAction, string> = {
  start: "启动",
  stop: "停止",
  restart: "重启",
  reload: "重载",
};

export function OverviewPage() {
  const [pendingAction, setPendingAction] = useState<ServiceAction | null>(null);
  const statusQuery = useStatusQuery({ live: true, busy: pendingAction !== null });
  const initializationQuery = useInitializationQuery();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const toast = useToast();
  const [switchingControl, setSwitchingControl] = useState(false);

  const runAction = async (action: ServiceAction) => {
    setPendingAction(action);
    try {
      const result = await api.service(action);
      if (result.status) {
        queryClient.setQueryData<StatusData>(queryKeys.status, (previous) => previous ? { ...previous, ...result.status } : previous);
      }
      toast({ title: `服务${actionLabels[action]}成功`, tone: "success" });
    } catch (error) {
      if (error instanceof ApiError && error.code === "E_TIMEOUT") {
        toast({
          title: `${actionLabels[action]}结果待确认`,
          description: "后台可能仍在处理，正在刷新实际状态，请勿重复操作。",
          tone: "info",
        });
      } else if (error instanceof ApiError && error.code === "E_BUSY") {
        toast({
          title: "已有服务操作正在执行",
          description: "本次请求未执行，正在刷新实际状态，请等待当前操作完成。",
          tone: "info",
        });
      } else {
        toast({
          title: `服务${actionLabels[action]}失败`,
          description: getErrorMessage(error),
          tone: "error",
        });
      }
    } finally {
      // A reply timeout does not cancel the daemon transaction. Refresh on every
      // outcome instead of leaving the last running snapshot after an error.
      try {
        await queryClient.invalidateQueries({ queryKey: queryKeys.status });
      } finally {
        setPendingAction(null);
      }
    }
  };

  const setControlMode = async (mode: "auto" | "manual") => {
    setSwitchingControl(true);
    try {
      if (mode === "auto") await api.setControlAuto();
      else await api.setControlManual();
      toast({ title: mode === "auto" ? "已切回自动模式" : "已切回手动模式", tone: "success" });
      await queryClient.invalidateQueries({ queryKey: queryKeys.status });
    } catch (error) {
      toast({ title: "切换控制模式失败", description: getErrorMessage(error), tone: "error" });
    } finally {
      setSwitchingControl(false);
    }
  };

  const status = statusQuery.data;
  const backgroundBusy = Boolean(status?.phase && ["preparing", "switching", "verifying", "rolling_back"].includes(status.phase));
  const serviceBusy = pendingAction !== null || backgroundBusy;
  const activeAction = pendingAction ?? (backgroundBusy ? status?.action : null);
  const statusLabel = serviceBusy
    ? (activeAction && actionLabels[activeAction] ? `正在${actionLabels[activeAction]}` : "正在处理")
    : (status?.running ? "运行中" : "已停止");
  const actionsDisabled = serviceBusy || switchingControl || Boolean(statusQuery.error);

  return (
    <div className="space-y-4">
      <PageTitle
        title="概览"
        description="运行状态与快捷操作"
        action={
          <Button
            variant="secondary"
            size="icon"
            aria-label="刷新概览"
            onClick={() => {
              void queryClient.invalidateQueries({ queryKey: queryKeys.status });
              void queryClient.invalidateQueries({ queryKey: queryKeys.initialization });
            }}
          >
            <RefreshCcw size={17} />
          </Button>
        }
      />

      {initializationQuery.data && !initializationQuery.data.complete ? (
        <Card className="border-info/30 bg-info/5 p-4">
          <div className="flex items-center justify-between gap-3">
            <div className="min-w-0">
              <p className="text-sm font-semibold">{initializationQuery.data.core_present ? "部分组件待补齐" : "模块已安装，核心待初始化"}</p>
              <p className="mt-1 text-[11px] leading-5 text-fg-muted">安装模块不下载组件；进入初始化页，由 Rust 后台完成整套安装。不会自动启动代理。</p>
            </div>
            <Button size="sm" variant="secondary" onClick={() => navigate("/initialize")}>组件初始化</Button>
          </div>
        </Card>
      ) : null}
      {statusQuery.isLoading ? (
        <PageSkeleton />
      ) : statusQuery.error && !status ? (
        <ErrorState error={statusQuery.error} onRetry={() => void statusQuery.refetch()} />
      ) : status ? (
        <>
          <Card className="overflow-hidden">
            {statusQuery.error ? (
              <div role="status" className="border-b border-warning/30 bg-warning-soft px-4 py-3 text-xs text-warning">
                状态刷新失败，以下为上次读取的状态。请刷新概览确认结果。
              </div>
            ) : null}
            {status.last_error && !serviceBusy ? (
              <div role="alert" className="border-b border-danger/30 bg-danger-soft px-4 py-3 text-xs text-danger">
                上次服务操作异常：{status.last_error}
              </div>
            ) : null}
            <div className="relative overflow-hidden bg-gradient-to-br from-primary/10 via-surface to-surface px-4 pb-4 pt-5">
              <div className="absolute -right-10 -top-12 h-36 w-36 rounded-full bg-primary/10 blur-2xl" aria-hidden />
              <div className="relative flex items-start justify-between gap-3">
                <div>
                  <p className="text-[11px] font-medium uppercase tracking-[0.16em] text-fg-muted">Box for Root</p>
                  <div className="mt-2 flex items-center gap-2">
                    <span
                      className={cn(
                        "h-2.5 w-2.5 rounded-full",
                        status.running ? "bg-success shadow-[0_0_0_4px_var(--color-success-soft)]" : "bg-fg-subtle",
                      )}
                    />
                    <h2 className="text-2xl font-semibold tracking-tight">{statusLabel}</h2>
                  </div>
                  <p className="mt-1 text-xs text-fg-muted">
                    {status.core} · {status.mode} · PID {status.pid ?? "-"} ·{" "}
                    {status.control?.mode === "manual" ? "手动控制" : "自动控制"}
                  </p>
                </div>
                <Badge tone={serviceBusy ? "info" : status.last_error ? "danger" : status.running ? "success" : "neutral"} className="mt-1">
                  {serviceBusy ? "处理中" : status.last_error ? "操作异常" : status.running ? "服务正常" : "服务停止"}
                </Badge>
              </div>

              <div className="relative mt-5 grid grid-cols-2 gap-2">
                <div className="rounded-xl border border-border/70 bg-surface/80 px-3 py-2.5">
                  <p className="text-[10px] text-fg-muted">配置</p>
                  <p className="mt-0.5 truncate text-xs font-medium">{status.config_exists ? status.config : "配置文件缺失"}</p>
                </div>
                <div className="rounded-xl border border-border/70 bg-surface/80 px-3 py-2.5">
                  <p className="text-[10px] text-fg-muted">订阅</p>
                  <p className="mt-0.5 text-xs font-medium">{status.subscriptions} 个</p>
                </div>
                <div className="rounded-xl border border-border/70 bg-surface/80 px-3 py-2.5">
                  <p className="text-[10px] text-fg-muted">活动任务</p>
                  <p className="mt-0.5 text-xs font-medium">{status.active_tasks} 个</p>
                </div>
                <div className="rounded-xl border border-border/70 bg-surface/80 px-3 py-2.5">
                  <p className="text-[10px] text-fg-muted">模式</p>
                  <p className="mt-0.5 text-xs font-medium">{status.mode}</p>
                </div>
              </div>
            </div>
            <div className="grid grid-cols-4 gap-2 border-t border-border bg-surface p-3">
              <Button
                size="sm"
                variant="primary"
                loading={pendingAction === "start"}
                disabled={status.running || actionsDisabled}
                onClick={() => void runAction("start")}
                icon={<Play size={14} />}
              >
                启动
              </Button>
              <Button
                size="sm"
                variant="secondary"
                loading={pendingAction === "stop"}
                disabled={!status.running || actionsDisabled}
                onClick={() => void runAction("stop")}
                icon={<Square size={13} />}
              >
                停止
              </Button>
              <Button
                size="sm"
                variant="secondary"
                loading={pendingAction === "restart"}
                disabled={!status.running || actionsDisabled}
                onClick={() => void runAction("restart")}
                icon={<RotateCw size={14} />}
              >
                重启
              </Button>
              <Button
                size="sm"
                variant="secondary"
                loading={pendingAction === "reload"}
                disabled={!status.running || actionsDisabled}
                onClick={() => void runAction("reload")}
                icon={<RefreshCcw size={14} />}
              >
                重载
              </Button>
            </div>
            <div className="flex items-center justify-between gap-3 border-t border-border bg-surface px-3 py-2.5">
              <span className="text-[11px] text-fg-muted">
                {status.control?.mode === "manual"
                  ? "手动模式下，网络事件不会自动覆盖当前启停状态"
                  : "自动模式下，Wi-Fi 策略可决定启停"}
              </span>
              {status.control?.mode === "manual" ? (
                <Button
                  size="sm"
                  variant="secondary"
                  loading={switchingControl}
                  disabled={switchingControl || serviceBusy}
                  onClick={() => void setControlMode("auto")}
                >
                  切回自动
                </Button>
              ) : (
                <Button
                  size="sm"
                  variant="secondary"
                  loading={switchingControl}
                  disabled={switchingControl || serviceBusy}
                  onClick={() => void setControlMode("manual")}
                >
                  切回手动
                </Button>
              )}
            </div>
          </Card>

          <div className="grid grid-cols-2 gap-3">
            <button
              type="button"
              onClick={() => navigate("/subscriptions")}
              className="group rounded-2xl border border-border bg-surface p-4 text-left shadow-sm transition-colors hover:border-primary/30 hover:bg-primary-soft/20"
            >
              <div className="flex items-center justify-between">
                <span className="flex h-9 w-9 items-center justify-center rounded-xl bg-primary-soft text-primary"><RadioTower size={18} /></span>
                <ArrowUpRight size={16} className="text-fg-subtle transition-transform group-hover:-translate-y-0.5 group-hover:translate-x-0.5" />
              </div>
              <p className="mt-3 text-sm font-semibold">订阅</p>
              <p className="mt-0.5 text-xs text-fg-muted">{status.subscriptions} 个订阅源</p>
            </button>
            <button
              type="button"
              onClick={() => navigate("/groups")}
              className="group rounded-2xl border border-border bg-surface p-4 text-left shadow-sm transition-colors hover:border-primary/30 hover:bg-primary-soft/20"
            >
              <div className="flex items-center justify-between">
                <span className="flex h-9 w-9 items-center justify-center rounded-xl bg-info-soft text-info"><Layers3 size={18} /></span>
                <ArrowUpRight size={16} className="text-fg-subtle transition-transform group-hover:-translate-y-0.5 group-hover:translate-x-0.5" />
              </div>
              <p className="mt-3 text-sm font-semibold">策略组</p>
              <p className="mt-0.5 text-xs text-fg-muted">管理节点分组</p>
            </button>
            <button
              type="button"
              onClick={() => navigate("/rules")}
              className="group rounded-2xl border border-border bg-surface p-4 text-left shadow-sm transition-colors hover:border-primary/30 hover:bg-primary-soft/20"
            >
              <div className="flex items-center justify-between">
                <span className="flex h-9 w-9 items-center justify-center rounded-xl bg-warning-soft text-warning"><ListTree size={18} /></span>
                <ArrowUpRight size={16} className="text-fg-subtle transition-transform group-hover:-translate-y-0.5 group-hover:translate-x-0.5" />
              </div>
              <p className="mt-3 text-sm font-semibold">规则</p>
              <p className="mt-0.5 text-xs text-fg-muted">按顺序匹配流量</p>
            </button>
            <button
              type="button"
              onClick={() => navigate("/logs")}
              className="group rounded-2xl border border-border bg-surface p-4 text-left shadow-sm transition-colors hover:border-primary/30 hover:bg-primary-soft/20"
            >
              <div className="flex items-center justify-between">
                <span className="flex h-9 w-9 items-center justify-center rounded-xl bg-success-soft text-success"><Activity size={18} /></span>
                <ArrowUpRight size={16} className="text-fg-subtle transition-transform group-hover:-translate-y-0.5 group-hover:translate-x-0.5" />
              </div>
              <p className="mt-3 text-sm font-semibold">日志</p>
              <p className="mt-0.5 text-xs text-fg-muted">最近运行记录</p>
            </button>
          </div>

          <div className="flex items-center justify-between rounded-2xl border border-border bg-surface px-4 py-3 text-xs text-fg-muted">
            <span className="flex items-center gap-2"><Gauge size={16} /> 核心 {status.core}</span>
            <a
              href="http://127.0.0.1:9090/ui/"
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-1 font-medium text-primary"
            >
              打开面板 <ArrowUpRight size={14} />
            </a>
          </div>
        </>
      ) : null}
    </div>
  );
}
