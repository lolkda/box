import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Ban, Download, ListChecks, RefreshCcw } from "lucide-react";
import { Link } from "react-router-dom";
import { api } from "../../api/client";
import { queryKeys, useInitializationQuery } from "../../api/queries";
import type { CoreChoice, InitializationStatus, TaskInfo } from "../../api/types";
import { TaskComponents } from "../../components/task-components";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { Card, CardBody, CardHeader } from "../../components/ui/card";
import { ErrorState } from "../../components/ui/error-state";
import { PageTitle } from "../../components/ui/page-title";
import { PageSkeleton } from "../../components/ui/skeleton";
import { useToast } from "../../components/ui/toast";
import { getErrorMessage, taskStateMeta } from "../../lib/utils";

export function InitializePage() {
  const query = useInitializationQuery();
  const client = useQueryClient();
  const toast = useToast();
  const [selection, setSelection] = useState<CoreChoice>("stable");
  const [updating, setUpdating] = useState<"start" | "cancel" | null>(null);
  const data = query.data;
  const busy = data?.active_task?.state === "running";
  const active = data?.active_task?.kind === "initialize" ? data.active_task : null;
  const task = active || data?.last_task;
  const selectedCore = data?.core_present ? data.core_choice || "stable" : selection;

  const invalidate = () => {
    void client.invalidateQueries({ queryKey: queryKeys.initialization });
    void client.invalidateQueries({ queryKey: queryKeys.tasks });
    void client.invalidateQueries({ queryKey: queryKeys.status });
  };
  const syncTask = (result: TaskInfo) => {
    client.setQueryData<TaskInfo[]>(queryKeys.tasks, (previous) => [result, ...(previous || []).filter((item) => item.id !== result.id)]);
    client.setQueryData<InitializationStatus>(queryKeys.initialization, (previous) => previous ? {
      ...previous, last_task: result, active_task: result.state === "running" ? result : null,
    } : previous);
    invalidate();
  };
  const start = async () => {
    setUpdating("start");
    try {
      const result = await api.initStart(selectedCore);
      syncTask(result);
      toast({ title: "已开始后台初始化", description: "关闭页面后仍会由 Rust 继续执行", tone: "info" });
    } catch (error) {
      toast({ title: "初始化未启动", description: getErrorMessage(error), tone: "error" });
      invalidate();
    } finally { setUpdating(null); }
  };
  const cancel = async () => {
    if (!active) return;
    setUpdating("cancel");
    try {
      const result = await api.taskCancel(active.id);
      syncTask(result);
      toast({ title: result.state === "canceled" ? "初始化已取消" : "已请求取消，正在安全停止", tone: "info" });
    } catch (error) {
      toast({ title: "当前阶段未取消", description: getErrorMessage(error), tone: "error" });
      invalidate();
    } finally { setUpdating(null); }
  };

  return (
    <div className="space-y-4">
      <PageTitle title="组件初始化" description="模块安装只部署管理底座，组件由 Rust 后台安装"
        action={<Button variant="secondary" size="icon" aria-label="重新检测组件" onClick={() => void query.refetch()}><RefreshCcw size={17} /></Button>} />
      {query.isLoading ? <PageSkeleton /> : query.error ? (
        <>
          <ErrorState error={query.error} onRetry={() => void query.refetch()} />
          <p className="text-xs leading-5 text-fg-muted">请确认模块与管理器版本一致；安装或升级后可能需要重启设备，使管理后端就绪。</p>
        </>
      ) : data ? (
        <>
          <Card>
            <CardHeader title="全套组件" description="GeoX、yq、curl 和一个代理核心；已安装的可用组件直接复用"
              action={<Badge tone={data.complete ? "success" : "warning"}>{data.complete ? "全套已就绪" : "待补齐"}</Badge>} />
            <CardBody>
              <div className="space-y-3">
                {data.components.map((component) => (
                  <div key={component.id} className="rounded-xl border border-border p-3">
                    <div className="flex items-center justify-between gap-3">
                      <p className="text-sm font-medium">{component.label}</p>
                      <Badge tone={component.available ? "success" : component.state === "unverified" ? "danger" : "neutral"}>
                        {component.available ? "可复用" : component.state === "unverified" ? "未通过检查" : "缺少"}
                      </Badge>
                    </div>
                    {component.version ? <p className="mt-1 whitespace-pre-wrap break-all font-mono text-[10px] text-fg-muted">{component.version}</p> : null}
                    {component.detail ? <p className="mt-1 break-all text-[11px] leading-5 text-fg-muted">{component.detail}</p> : null}
                  </div>
                ))}
                <p className="text-[11px] text-fg-muted">zashboard 面板随模块内置，不加入本次下载。</p>
              </div>
            </CardBody>
          </Card>

          <Card>
            <CardHeader title="代理核心" description="普通稳定版、Alpha 与 Smart 互斥" />
            <CardBody>
              {data.core_present && data.core_choice === null ? (
                <p className="text-xs leading-5 text-fg-muted">已有核心的分支未识别；只检查和复用，不会用默认稳定版覆盖。</p>
              ) : (
                <label className="block text-xs font-medium">
                  核心版本
                  <select className="mt-2 h-11 w-full rounded-xl border border-border bg-surface-muted px-3 text-sm disabled:opacity-60"
                    aria-label="核心版本" value={selectedCore} disabled={data.core_present || busy || Boolean(updating)}
                    onChange={(event) => setSelection(event.target.value as CoreChoice)}>
                    {data.core_options.map((option) => <option key={option.id} value={option.id} disabled={!option.available}>{option.label}{option.reason ? `（${option.reason}）` : ""}</option>)}
                  </select>
                </label>
              )}
              {data.core_present ? <p className="mt-2 text-[11px] leading-5 text-fg-muted">已有核心将保留；初始化不会切换分支或覆盖现有文件。未通过检查的旧文件需要通过显式维护处理。</p> : null}
              <p className="mt-3 text-[11px] leading-5 text-fg-muted">下载沿用已有镜像和 Token 设置，组件传输要求 HTTPS。<Link className="text-primary underline" to="/settings">调整下载设置</Link></p>
              {busy && !active ? <p className="mt-3 text-xs text-warning">{data.active_task?.title || "其他变更任务"}正在运行，请等待任务结束。</p> : null}
              <div className="mt-4 flex flex-wrap gap-2">
                <Button icon={<Download size={16} />} loading={updating === "start"} disabled={busy || Boolean(updating) || data.complete} onClick={() => void start()}>
                  {data.complete ? "组件已齐全" : task && ["failed", "interrupted", "canceled"].includes(task.state) ? "补齐未完成组件" : "初始化全部组件"}
                </Button>
                <Link to="/tasks" className="inline-flex h-10 items-center gap-1 rounded-xl border border-border px-3 text-xs text-fg-muted"><ListChecks size={15} />任务中心与日志</Link>
              </div>
            </CardBody>
          </Card>

          {task ? (
            <Card>
              <CardHeader title="最近初始化任务" description={task.id}
                action={<Badge tone={taskStateMeta(task.state).tone}>{taskStateMeta(task.state).label}</Badge>} />
              <CardBody>
                {task.components?.length ? <TaskComponents components={task.components} /> : <p className="text-xs text-fg-muted">暂无逐项结果，请查看任务日志。</p>}
                {active?.cancel_requested ? <p role="status" className="mt-3 text-xs text-info">正在安全停止，尚未确认取消完成；不会继续后续组件。</p> : active?.phase === "installing" ? (
                  <p role="status" className="mt-3 text-xs text-warning">正在发布正式文件，此阶段不可取消。</p>
                ) : null}
                {active ? <Button className="mt-3" variant="secondary" icon={<Ban size={15} />} disabled={!active.cancelable || Boolean(updating) || Boolean(active.cancel_requested)} loading={updating === "cancel"} onClick={() => void cancel()}>
                  {active.cancel_requested ? "正在安全取消" : "取消初始化"}
                </Button> : null}
                <p className="mt-3 text-[11px] leading-5 text-fg-muted">关闭页面不会取消。下载或等待阶段可取消，文件发布阶段由后端保护；失败、中断或取消后保留成功项，下次只补齐剩余组件。</p>
              </CardBody>
            </Card>
          ) : null}

          <Card>
            <CardHeader title="安装完成不等于代理已运行" />
            <CardBody>
              <Badge tone={data.can_start ? "info" : "warning"}>{data.can_start ? "本地启动前置条件齐全" : "启动前置条件待处理"}</Badge>
              {data.start_blockers.length ? <ul className="mt-2 list-inside list-disc text-xs leading-6 text-fg-muted">{data.start_blockers.map((reason, index) => <li key={`${index}-${reason}`}>{reason}</li>)}</ul> : null}
              <p className="mt-2 text-[11px] leading-5 text-fg-muted">yq/curl 下载失败不会额外禁止可用核心启动。最终配置、订阅和网络健康在手动启动时检查；初始化不会自动启动代理或更改开机自启设置。</p>
              <Link to="/" className="mt-3 inline-block text-xs text-primary underline">返回概览，手动启动</Link>
            </CardBody>
          </Card>
        </>
      ) : null}
    </div>
  );
}
