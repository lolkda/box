import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { AppShell } from "./shell";
import { OverviewPage } from "../features/overview/overview-page";
import { ToastProvider } from "../components/ui/toast";
import { clearKsuSpawnMock, installKsuSpawnMock } from "../test/ksu-spawn-mock";

function installStatusMock(core = "mihomo", controlMode: "auto" | "manual" = "auto") {
  installKsuSpawnMock((command) => {
    let payload;
    if (command.includes("status") && command.includes("--json")) {
      payload = {
        ok: true,
        data: { running: true, pid: 1234, core, mode: "tproxy", config: "config.yaml", config_exists: true, subscriptions: 2, active_tasks: 0, control: { mode: controlMode, desired: "running" } },
        meta: { version: 1 },
      };
    } else if (command.includes("task") && command.includes("list")) {
      payload = { ok: true, data: { items: [] }, meta: { version: 1 } };
    } else if (command.includes("logs")) {
      payload = { ok: true, data: { file: "/tmp/runs.log", lines: ["2026-11-23 08:00:00 [Info]: ready"] }, meta: { version: 1 } };
    } else {
      payload = { ok: true, data: {}, meta: { version: 1 } };
    }
    return { stdout: JSON.stringify(payload) };
  });
}

function renderApp() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const router = createMemoryRouter(
    [{ path: "/", element: <AppShell />, children: [{ index: true, element: <OverviewPage /> }] }],
    { initialEntries: ["/"] },
  );
  return render(
    <QueryClientProvider client={client}>
      <ToastProvider>
        <RouterProvider router={router} />
      </ToastProvider>
    </QueryClientProvider>,
  );
}

describe("AppShell", () => {
  beforeEach(() => installStatusMock());
  afterEach(() => {
    clearKsuSpawnMock();
  });

  it("renders the bottom navigation and overview status", async () => {
    renderApp();
    expect(screen.getByRole("navigation", { name: "主导航" })).toBeInTheDocument();
    for (const label of ["概览", "订阅", "策略", "规则", "更多"]) {
      expect(screen.getAllByText(label).length).toBeGreaterThan(0);
    }
    expect(await screen.findByText("运行中")).toBeInTheDocument();
    expect(await screen.findByText("mihomo · tproxy · PID 1234 · 自动控制")).toBeInTheDocument();
  });

  it("switches manual control back to auto", async () => {
    installStatusMock("mihomo", "manual");
    renderApp();
    expect(await screen.findByText(/手动控制/)).toBeInTheDocument();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "切回自动" }));
    expect(await screen.findByText("已切回自动模式")).toBeInTheDocument();
  });

  it("switches automatic control back to manual", async () => {
    installStatusMock("mihomo", "auto");
    renderApp();
    expect(await screen.findByText(/自动控制/)).toBeInTheDocument();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "切回手动" }));
    expect(await screen.findByText("已切回手动模式")).toBeInTheDocument();
  });

  it("does not render the top app bar or task shortcut", async () => {
    renderApp();
    expect(await screen.findByText("运行中")).toBeInTheDocument();
    expect(screen.queryByText("KernelSU WebUI")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("任务中心")).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/个任务运行中/)).not.toBeInTheDocument();
  });

  it("shows a manual initialization nudge without auto-starting components or proxy", async () => {
    const commands: string[] = [];
    installKsuSpawnMock((command) => {
      commands.push(command);
      let data: unknown = {};
      if (command.includes("'init' 'status'")) {
        data = {
          complete: false, core_present: false, core_choice: "stable", can_start: false,
          start_check: "prerequisites", start_blockers: ["core missing"], active_task: null, last_task: null,
          core_options: [
            { id: "stable", label: "mihomo 稳定版", available: true, reason: null },
            { id: "alpha", label: "mihomo Alpha", available: true, reason: null },
            { id: "smart", label: "mihomo Smart", available: false, reason: "仅支持 aarch64" },
          ],
          components: ["core", "geox", "yq", "curl"].map((id) => ({
            id, label: id, available: false, exists: false, state: "missing", version: null, detail: null,
          })),
        };
      } else if (command.includes("'status' '--json'")) {
        data = { running: false, pid: null, core: "mihomo", mode: "tproxy", config: "config.yaml", config_exists: true, subscriptions: 0, active_tasks: 0, control: { mode: "manual", desired: "stopped" } };
      } else if (command.includes("'task' 'list'")) {
        data = { items: [] };
      }
      return { stdout: JSON.stringify({ ok: true, data, meta: { version: 2 } }) };
    });
    renderApp();
    expect(await screen.findByText("模块已安装，核心待初始化")).toBeInTheDocument();
    expect(screen.getByText(/不会自动启动代理/)).toBeInTheDocument();
    expect(commands.some((command) => command.includes("'init' 'start'") || command.includes("'service'"))).toBe(false);
  });

  it("shows an upgrade message when ksu.spawn is unavailable", async () => {
    (window as Window & { ksu?: unknown }).ksu = { exec() {} };
    renderApp();
    expect(await screen.findByText("请升级 KernelSU")).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: "主导航" })).not.toBeInTheDocument();
  });

});
