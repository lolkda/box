import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { api, ApiError } from "../../api/client";
import { queryKeys } from "../../api/queries";
import type { InitializationStatus, TaskInfo } from "../../api/types";
import { ToastProvider } from "../../components/ui/toast";
import { InitializePage } from "./initialize-page";

const clients: QueryClient[] = [];
function snapshot(overrides: Partial<InitializationStatus> = {}): InitializationStatus {
  return {
    complete: false, core_choice: "stable", core_present: false,
    core_options: [
      { id: "stable", label: "mihomo 稳定版", available: true, reason: null },
      { id: "alpha", label: "mihomo Alpha", available: true, reason: null },
      { id: "smart", label: "mihomo Smart", available: false, reason: "仅支持 aarch64" },
    ],
    components: [
      { id: "core", label: "mihomo 核心", available: false, exists: false, state: "missing", version: null, detail: "缺少核心" },
      { id: "geox", label: "GeoX 数据", available: false, exists: false, state: "missing", version: null, detail: null },
      { id: "yq", label: "yq", available: false, exists: false, state: "missing", version: null, detail: null },
      { id: "curl", label: "curl", available: false, exists: false, state: "missing", version: null, detail: null },
    ],
    can_start: false, start_check: "prerequisites", start_blockers: ["核心缺少"], active_task: null, last_task: null,
    ...overrides,
  };
}
function task(overrides: Partial<TaskInfo> = {}): TaskInfo {
  return {
    id: "20261128190000-1", kind: "initialize", title: "初始化全部组件", state: "running", pid: 1234,
    started_at: "2026-11-28 19:00:00", finished_at: "", exit_code: null, cancelable: true, output_size: 0,
    phase: "downloading", cancel_requested: false,
    components: [
      { id: "core", label: "mihomo 核心", state: "success", phase: "done", message: "安装完成" },
      { id: "geox", label: "GeoX 数据", state: "running", phase: "downloading", message: null },
      { id: "yq", label: "yq", state: "pending", phase: "preparing", message: null },
      { id: "curl", label: "curl", state: "pending", phase: "preparing", message: null },
    ], ...overrides,
  };
}
function show(data: InitializationStatus) {
  vi.spyOn(api, "initStatus").mockResolvedValue(data);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  clients.push(client);
  client.setQueryData(queryKeys.initialization, data);
  const router = createMemoryRouter([{ path: "/initialize", element: <InitializePage /> }], { initialEntries: ["/initialize"] });
  return render(<QueryClientProvider client={client}><ToastProvider><RouterProvider router={router} /></ToastProvider></QueryClientProvider>);
}
beforeEach(() => vi.restoreAllMocks());
afterEach(() => { clients.splice(0).forEach((client) => client.clear()); vi.restoreAllMocks(); });

describe("InitializePage", () => {
  it("defaults to stable, disables unsupported Smart and submits one whole task", async () => {
    const start = vi.spyOn(api, "initStart").mockResolvedValue(task());
    const legacy = vi.spyOn(api, "taskStart");
    const service = vi.spyOn(api, "service");
    show(snapshot());
    const select = screen.getByLabelText("核心版本");
    expect(select).toHaveValue("stable");
    expect(screen.getByRole("option", { name: /mihomo Smart/ })).toBeDisabled();
    expect(start).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "初始化全部组件" }));
    await waitFor(() => expect(start).toHaveBeenCalledExactlyOnceWith("stable"));
    expect(legacy).not.toHaveBeenCalled(); expect(service).not.toHaveBeenCalled();
  });
  it("selects Alpha for a new install without introducing component checkboxes", async () => {
    const start = vi.spyOn(api, "initStart").mockResolvedValue(task());
    show(snapshot());
    await userEvent.selectOptions(screen.getByLabelText("核心版本"), "alpha");
    await userEvent.click(screen.getByRole("button", { name: "初始化全部组件" }));
    await waitFor(() => expect(start).toHaveBeenCalledExactlyOnceWith("alpha"));
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
  });
  it("preserves an installed Alpha and never defaults it to stable", async () => {
    const start = vi.spyOn(api, "initStart").mockResolvedValue(task());
    show(snapshot({ core_present: true, core_choice: "alpha", can_start: true, start_blockers: [] }));
    expect(screen.getByLabelText("核心版本")).toHaveValue("alpha");
    expect(screen.getByLabelText("核心版本")).toBeDisabled();
    await userEvent.click(screen.getByRole("button", { name: "初始化全部组件" }));
    await waitFor(() => expect(start).toHaveBeenCalledExactlyOnceWith("alpha"));
  });
  it("does not pretend an unknown installed core is stable", () => {
    show(snapshot({ core_present: true, core_choice: null }));
    expect(screen.queryByLabelText("核心版本")).not.toBeInTheDocument();
    expect(screen.getByText(/已有核心的分支未识别/)).toBeInTheDocument();
  });
  it("restores per-component results and offers manual completion after failure", async () => {
    const failed = task({ state: "failed", cancelable: false, exit_code: 1, components: [
      { id: "core", label: "mihomo 核心", state: "skipped", phase: "done", message: "复用旧核心" },
      { id: "curl", label: "curl", state: "failed", phase: "done", message: "下载失败，请重试" },
    ] });
    const start = vi.spyOn(api, "initStart").mockResolvedValue(task());
    show(snapshot({ core_present: true, can_start: true, start_blockers: [], last_task: failed }));
    expect(screen.getByText("复用旧核心")).toBeInTheDocument();
    expect(screen.getByText("下载失败，请重试")).toBeInTheDocument();
    expect(screen.getByText("本地启动前置条件齐全")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "补齐未完成组件" }));
    await waitFor(() => expect(start).toHaveBeenCalledTimes(1));
  });
  it("reports accepted cooperative cancellation as pending, not completed", async () => {
    const active = task();
    show(snapshot({ active_task: active, last_task: active }));
    vi.spyOn(api, "taskCancel").mockImplementation(async () => {
      const pending = task({ cancel_requested: true, cancelable: false, phase: "canceling" });
      vi.mocked(api.initStatus).mockResolvedValue(snapshot({ active_task: pending, last_task: pending }));
      return pending;
    });
    await userEvent.click(screen.getByRole("button", { name: "取消初始化" }));
    await screen.findByText(/尚未确认取消完成/);
    expect(screen.getByRole("button", { name: "正在安全取消" })).toBeDisabled();
    expect(screen.queryByText("初始化已取消")).not.toBeInTheDocument();
  });
  it("does not submit a cancellation during protected publication", async () => {
    const cancel = vi.spyOn(api, "taskCancel");
    const active = task({ phase: "installing", cancelable: false });
    show(snapshot({ active_task: active, last_task: active }));
    expect(screen.getByRole("button", { name: "取消初始化" })).toBeDisabled();
    expect(screen.getByText(/正在发布正式文件，此阶段不可取消/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "取消初始化" }));
    expect(cancel).not.toHaveBeenCalled();
  });
  it("preserves results when the server rejects a stale cancellation", async () => {
    const active = task();
    const cancel = vi.spyOn(api, "taskCancel").mockRejectedValue(new ApiError("E_BUSY", "进入正式发布阶段，不可取消"));
    show(snapshot({ active_task: active, last_task: active }));
    await userEvent.click(screen.getByRole("button", { name: "取消初始化" }));
    await screen.findByText("当前阶段未取消");
    expect(cancel).toHaveBeenCalledExactlyOnceWith(active.id);
    expect(screen.getByText("安装完成")).toBeInTheDocument();
    expect(screen.queryByText("初始化已取消")).not.toBeInTheDocument();
  });
  it("blocks new initialization while another mutation task is running", () => {
    show(snapshot({ active_task: task({ kind: "sub-update", title: "更新订阅" }) }));
    expect(screen.getByRole("button", { name: "初始化全部组件" })).toBeDisabled();
    expect(screen.getByText(/更新订阅正在运行/)).toBeInTheDocument();
  });
});
