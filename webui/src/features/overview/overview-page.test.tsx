import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { OverviewPage } from "./overview-page";
import { ToastProvider } from "../../components/ui/toast";
import { clearKsuSpawnMock, installKsuSpawnMock } from "../../test/ksu-spawn-mock";

const clients: QueryClient[] = [];
function renderOverview() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  clients.push(client);
  render(<QueryClientProvider client={client}><ToastProvider><MemoryRouter><OverviewPage /></MemoryRouter></ToastProvider></QueryClientProvider>);
}
function statusData(running = true, phase = "applied", action = "start") {
  return { running, pid: running ? 1234 : null, core: "mihomo", mode: "tproxy", config: "config.yaml", config_exists: true, subscriptions: 1, active_tasks: 0, phase, action, control: { mode: "manual", desired: running ? "running" : "stopped" } };
}
function success(data: unknown) {
  return { stdout: JSON.stringify({ ok: true, data, meta: { version: 2 } }) };
}
afterEach(() => {
  cleanup();
  clients.splice(0).forEach((client) => client.clear());
  clearKsuSpawnMock();
});

describe("overview service feedback", () => {
  it("refreshes after a reply timeout without claiming the stop failed", async () => {
    let stopped = false;
    let statusReads = 0;
    installKsuSpawnMock((command) => {
      if (command.includes("'service' 'stop'")) {
        stopped = true;
        return { errno: 9, stdout: JSON.stringify({ ok: false, error: { code: "E_TIMEOUT", message: "operation may still be running" } }) };
      }
      if ((command.includes("'status' '--json'") && !command.includes("'init'"))) {
        statusReads++;
        return success(statusData(!stopped, "applied", stopped ? "stop" : "start"));
      }
      return success({ complete: true });
    });
    renderOverview();
    await screen.findByText("运行中");
    await userEvent.click(screen.getByRole("button", { name: "停止" }));
    expect(await screen.findByText("停止结果待确认")).toBeInTheDocument();
    expect(await screen.findByText("已停止")).toBeInTheDocument();
    expect(screen.queryByText("服务停止失败")).not.toBeInTheDocument();
    expect(statusReads).toBeGreaterThan(1);
  });

  it("refreshes status and reports a real cleanup error as a failure", async () => {
    let stopRequested = false;
    let statusReads = 0;
    installKsuSpawnMock((command) => {
      if (command.includes("'service' 'stop'")) {
        stopRequested = true;
        return { errno: 1, stdout: JSON.stringify({ ok: false, error: { code: "E_COMMAND", message: "network rule cleanup failed" } }) };
      }
      if ((command.includes("'status' '--json'") && !command.includes("'init'"))) {
        statusReads++;
        return success({ ...statusData(true, stopRequested ? "manual" : "applied", stopRequested ? "stop" : "start"), last_error: stopRequested ? "network rule cleanup failed" : null });
      }
      return success({ complete: true });
    });
    renderOverview();
    await screen.findByText("运行中");
    await userEvent.click(screen.getByRole("button", { name: "停止" }));
    expect(await screen.findByText("服务停止失败")).toBeInTheDocument();
    expect(statusReads).toBeGreaterThan(1);
    expect(screen.getByText("运行中")).toBeInTheDocument();
  });

  it("shows a stop still running after returning to overview and blocks repeat actions", async () => {
    installKsuSpawnMock((command) => (command.includes("'status' '--json'") && !command.includes("'init'"))
      ? success(statusData(true, "switching", "stop"))
      : success({ complete: true }));
    renderOverview();
    expect(await screen.findByText("正在停止")).toBeInTheDocument();
    for (const label of ["启动", "停止", "重启", "重载"]) {
      expect(screen.getByRole("button", { name: label })).toBeDisabled();
    }
    expect(screen.queryByText("服务正常")).not.toBeInTheDocument();
  });

  it("keeps polling a timed-out transaction until the stop actually finishes", async () => {
    let requested = false;
    let finished = false;
    let statusReads = 0;
    let stopRequests = 0;
    installKsuSpawnMock((command) => {
      if (command.includes("'service' 'stop'")) {
        requested = true;
        stopRequests++;
        return { errno: 9, stdout: JSON.stringify({ ok: false, error: { code: "E_TIMEOUT", message: "operation may still be running" } }) };
      }
      if (command.includes("'status' '--json'") && !command.includes("'init'")) {
        statusReads++;
        return success(statusData(!finished, requested && !finished ? "switching" : "applied", requested ? "stop" : "start"));
      }
      return success({ complete: true });
    });
    renderOverview();
    await screen.findByText("运行中");
    await userEvent.click(screen.getByRole("button", { name: "停止" }));
    await screen.findByText("停止结果待确认");
    await waitFor(() => expect(statusReads).toBeGreaterThan(1));
    expect(screen.getByText("正在停止")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "重启" })).toBeDisabled();
    finished = true;
    expect(await screen.findByText("已停止", {}, { timeout: 2500 })).toBeInTheDocument();
    expect(stopRequests).toBe(1);
    expect(screen.queryByText("服务停止失败")).not.toBeInTheDocument();
  });

  it("shows a later backend cleanup failure without treating a running core as healthy", async () => {
    let requested = false;
    installKsuSpawnMock((command) => {
      if (command.includes("'service' 'stop'")) {
        requested = true;
        return { errno: 9, stdout: JSON.stringify({ ok: false, error: { code: "E_TIMEOUT", message: "operation may still be running" } }) };
      }
      if (command.includes("'status' '--json'") && !command.includes("'init'")) {
        return success({ ...statusData(true, requested ? "manual" : "applied", requested ? "stop" : "start"), last_error: requested ? "permission denied during cleanup" : null });
      }
      return success({ complete: true });
    });
    renderOverview();
    await screen.findByText("运行中");
    await userEvent.click(screen.getByRole("button", { name: "停止" }));
    expect(await screen.findByText(/上次服务操作异常：permission denied during cleanup/)).toBeInTheDocument();
    expect(screen.getByText("运行中")).toBeInTheDocument();
    expect(screen.queryByText("服务正常")).not.toBeInTheDocument();
    expect(screen.queryByText("服务停止成功")).not.toBeInTheDocument();
  });

  it("does not confuse a rejected busy request with an executed stop", async () => {
    let requested = false;
    installKsuSpawnMock((command) => {
      if (command.includes("'service' 'stop'")) {
        requested = true;
        return { errno: 6, stdout: JSON.stringify({ ok: false, error: { code: "E_BUSY", message: "service operation in progress" } }) };
      }
      if (command.includes("'status' '--json'") && !command.includes("'init'")) {
        return success(statusData(true, requested ? "verifying" : "applied", requested ? "start" : "start"));
      }
      return success({ complete: true });
    });
    renderOverview();
    await screen.findByText("运行中");
    await userEvent.click(screen.getByRole("button", { name: "停止" }));
    expect(await screen.findByText("已有服务操作正在执行")).toBeInTheDocument();
    expect(await screen.findByText("正在启动")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "停止" })).toBeDisabled();
    expect(screen.queryByText("服务停止成功")).not.toBeInTheDocument();
  });
});
