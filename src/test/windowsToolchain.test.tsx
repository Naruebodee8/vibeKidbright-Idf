import { StrictMode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import App from "../App";

const fixture = vi.hoisted(() => ({
  check: vi.fn(),
  repair: vi.fn(),
  install: vi.fn(),
  invoke: vi.fn(),
  progress: new Set<(event: { payload: unknown }) => void>(),
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => fixture.invoke(...args) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: (event: { payload: unknown }) => void) => {
    if (name === "toolchain-progress") fixture.progress.add(handler);
    return () => fixture.progress.delete(handler);
  },
}));
vi.mock("../AiChat", () => ({ default: () => null }));
vi.mock("../CodeEditor", () => ({ default: () => null }));
vi.mock("../WikiView", () => ({ default: () => null }));
vi.mock("../SimulatorPanel", () => ({ default: () => null }));

const ready = { status: "ready", version: "1.0.1", path: "D:/toolchain" };
const broken = {
  status: "needs_repair", platform: "windows", managed: true, version: null,
  path: "D:/toolchain", message: "Cannot launch Scripts/python.exe",
};

beforeEach(() => {
  vi.resetAllMocks();
  fixture.invoke.mockImplementation(async (name: string) => {
    if (name === "check_toolchain") return fixture.check();
    if (name === "repair_toolchain_paths") return fixture.repair();
    if (name === "download_toolchain") return fixture.install();
    if (name === "get_idf_custom_paths") return { idf_path: "", tools_path: "" };
    if (name === "list_serial_ports" || name === "list_project_files") return [];
    if (name === "get_toolchain_storage") return {
      required_bytes: 12 * 1024 ** 3,
      options: [{ install_dir: "D:/toolchain", available_bytes: 20 * 1024 ** 3, sufficient: true }],
      recommended_dir: "D:/toolchain",
    };
    return null;
  });
});
afterEach(() => { cleanup(); fixture.progress.clear(); localStorage.clear(); });

describe("Windows SDK status shared by setup and Build/Flash", () => {
  it("checks once at startup and clears Ready when a later F5 check fails", async () => {
    fixture.check.mockResolvedValueOnce(ready).mockRejectedValueOnce(Error("Python check failed"));
    render(<StrictMode><App /></StrictMode>);
    expect(await screen.findByRole("button", { name: /Build & Flash/ })).toBeEnabled();
    expect(fixture.check).toHaveBeenCalledOnce();
    expect(fixture.invoke.mock.calls.some(([name]) => name === "check_esp_idf")).toBe(false);
    fireEvent.keyDown(window, { key: "F5" });
    expect(await screen.findByRole("button", { name: "Toolchain Required" })).toBeDisabled();
    expect(screen.queryByText("Ready")).not.toBeInTheDocument();
    expect(fixture.check).toHaveBeenCalledTimes(2);
  });

  it("shows the repair error, then enables Build/Flash only after a successful retry and check", async () => {
    fixture.check.mockResolvedValueOnce(broken).mockResolvedValueOnce(ready);
    fixture.repair.mockRejectedValueOnce(Error("Access denied: pyvenv.cfg")).mockResolvedValueOnce("repaired");
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Repair Python Paths" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Access denied: pyvenv.cfg"));
    expect(screen.getByRole("button", { name: "Toolchain Required" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Repair Python Paths" }));
    expect(await screen.findByRole("button", { name: /Build & Flash/ })).toBeEnabled();
    expect(fixture.check).toHaveBeenCalledTimes(2);
    expect(fixture.install).not.toHaveBeenCalled();
  });

  it("ignores a premature done event and uses one verification after the installer returns", async () => {
    fixture.check.mockResolvedValueOnce({ status: "not_installed" }).mockResolvedValueOnce(broken);
    let finish!: () => void;
    fixture.install.mockImplementation(() => new Promise<void>(resolve => { finish = resolve; }));
    render(<App />);
    const button = await screen.findByLabelText("Install board toolchain");
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await waitFor(() => expect(fixture.install).toHaveBeenCalledOnce());
    act(() => {
      fixture.progress.forEach(handler => handler({ payload: { stage: "done", percent: 100, message: "Ready" } }));
    });
    expect(screen.queryByText("Ready")).not.toBeInTheDocument();
    expect(fixture.check).toHaveBeenCalledOnce();
    await act(async () => finish());
    expect(await screen.findByRole("alert")).toHaveTextContent("Cannot launch Scripts/python.exe");
    expect(screen.getByRole("button", { name: "Toolchain Required" })).toBeDisabled();
    expect(fixture.check).toHaveBeenCalledTimes(2);
  });

  it("rechecks after repair from the Setup / Repair dialog even if the widget was deferred", async () => {
    fixture.check.mockResolvedValueOnce(broken).mockResolvedValueOnce(broken);
    fixture.repair.mockResolvedValueOnce("repaired");
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "ใช้ Simulator ก่อน" }));
    fireEvent.click(screen.getByRole("button", { name: /Setup \/ Repair ESP-IDF/ }));
    fireEvent.click(screen.getByRole("button", { name: "Repair Python Paths" }));
    await waitFor(() => expect(fixture.check).toHaveBeenCalledTimes(2));
    expect(fixture.repair).toHaveBeenCalledOnce();
    expect(screen.queryByText("Ready")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Toolchain Required" })).toBeDisabled();
  });

  it("keeps managed repair unavailable for a custom SDK", async () => {
    fixture.check.mockResolvedValue({ ...broken, managed: false });
    render(<App />);
    expect(await screen.findByRole("alert")).toHaveTextContent(broken.message);
    fireEvent.click(screen.getByRole("button", { name: /Setup \/ Repair ESP-IDF/ }));
    await waitFor(() => expect(screen.getByRole("button", { name: /Start Auto Install/ })).toBeEnabled());
    expect(screen.queryByRole("button", { name: "Repair Python Paths" })).not.toBeInTheDocument();
  });
});

describe("macOS native SDK setup", () => {
  it("shows native prerequisites instead of Windows archives and repair actions", async () => {
    fixture.check.mockResolvedValue({ status: "not_installed", platform: "macos", version: null, path: "/fixture/.vibekidbright" });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "ใช้ Simulator ก่อน" }));
    fireEvent.click(screen.getByRole("button", { name: /Setup \/ Repair ESP-IDF/ }));
    expect(await screen.findByText(/xcode-select --install/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "ติดตั้ง ESP-IDF สำหรับ Mac" })).toBeInTheDocument();
    expect(screen.queryByText("frameworks.zip")).toBeNull();
    expect(screen.queryByText("Repair Python Paths")).toBeNull();
  });
});
