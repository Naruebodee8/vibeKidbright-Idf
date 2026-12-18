import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { SimulatorAdapter, SimulatorEvent } from "./simulator/SimulatorAdapter";
import { BuzzerAudio } from "./simulator/BuzzerAudio";

type Program = { source: string; revision: string };
type Host = { url: string; origin: string; session_id: string };
const opening = "กำลังเปิดตัวจำลอง…";

function explain(reason: unknown) {
  const message = String(reason);
  if (message.includes("ยังไม่มี") && message.includes("main.sim.js"))
    return "ไม่มีไฟล์จำลองในโปรเจกต์นี้ ให้ Vibe Coder สร้างไฟล์จำลอง แล้วกด Run Sim อีกครั้ง";
  if (message.includes("เลือกโปรเจกต์")) return "เปิดโปรเจกต์ก่อน แล้วกด Run Sim อีกครั้ง";
  if (message.includes("Diff")) return "มีไฟล์รอตรวจรับ กลับไปเลือก Keep หรือ Undo แล้วกด Run Sim อีกครั้ง";
  if (message.startsWith("ไฟล์ firmware เปลี่ยน") || message.startsWith("ไฟล์จำลองถูกแก้")) return message;
  if (/firmware|รุ่น|metadata|ถูกแก้/.test(message))
    return "ไฟล์จำลองไม่ตรงกับโปรเจกต์ ให้ Vibe Coder สร้างไฟล์จำลองใหม่ แล้วกด Run Sim อีกครั้ง";
  if (message.includes("บันทึกไฟล์")) return "บันทึกไฟล์ไม่สำเร็จ ตรวจสิทธิ์เขียนไฟล์แล้วกด Run Sim อีกครั้ง";
  if (/timeout|did not respond|ไม่ตอบ/.test(message)) return "Unity ไม่ตอบสนอง ปิดหน้าต่างนี้แล้วกด Run Sim อีกครั้ง";
  return "โหลด Unity หรือโปรแกรมจำลองไม่สำเร็จ ตรวจไฟล์จำลองแล้วกด Run Sim อีกครั้ง";
}

export default function SimulatorWindow() {
  const frame = useRef<HTMLIFrameElement>(null);
  const [message, setMessage] = useState(opening);
  const [muted, setMuted] = useState(false);
  const [audio] = useState(() => new BuzzerAudio());

  useEffect(() => {
    const player = getCurrentWindow();
    const sound = audio;
    let disposed = false;
    let host: Host | undefined;
    let bridge: SimulatorAdapter | undefined;
    let running: string | null = null;
    let loadedRevision: string | null = null;
    let ready = false;
    let pending: Program | null = null;
    let timer: ReturnType<typeof setTimeout>;
    let queue = Promise.resolve();

    function disconnect() {
      clearTimeout(timer);
      sound.stop();
      if (running) void bridge?.request("STOP", {}, running).catch(() => {});
      running = null;
      pending = null;
      loadedRevision = null;
      ready = false;
      bridge?.close();
      bridge = undefined;
      frame.current?.removeAttribute("src");
      if (host) void invoke("stop_simulator_host", { sessionId: host.session_id }).catch(() => {});
      host = undefined;
    }
    function fail(reason: unknown) {
      if (disposed) return;
      console.error("Run Sim", reason);
      disconnect();
      setMessage(explain(reason));
    }
    function enqueue(work: () => Promise<void>) {
      queue = queue.then(() => disposed ? undefined : work()).catch(fail);
    }
    async function prepare() {
      if (!pending || !ready || !bridge) return;
      const program = pending;
      pending = null;
      const adapter = bridge;
      const loaded = await adapter.request("LOAD_PROGRAM", {
        source: program.source, sourceRevision: program.revision, projectCompanion: true, waitForPlay: true, scene: 0,
      });
      if (disposed || adapter !== bridge) return;
      if (loaded.type !== "PROGRAM_LOADED" || loaded.payload.sourceRevision !== program.revision)
        throw Error("Unity did not acknowledge the current program");
      // Unity owns the Play/Stop controls. Wiring time has no startup deadline.
      loadedRevision = program.revision;
      clearTimeout(timer);
      setMessage("");
    }
    function event(e: SimulatorEvent) {
      if (disposed) return;
      if (e.type === "READY") {
        ready = true;
        enqueue(prepare);
      } else if (e.type === "CLOSE_REQUESTED") {
        void player.close();
      } else if (e.type === "ERROR" && !e.requestId) {
        fail(e.payload.message);
      } else if (e.type === "RUN_STARTED" && e.runId && loadedRevision && e.payload.sourceRevision === loadedRevision) {
        running = e.runId;
        sound.begin(running);
      } else if (e.type === "RUN_ENDED" && e.payload.reason === "error" && e.payload.sourceRevision === loadedRevision) {
        fail(e.payload.message);
      } else if (running && e.runId === running) {
        if (e.type === "RUN_ENDED") {
          sound.stop();
          running = null;
        } else if (e.type === "BUZZER") {
          sound.update(running, e.payload);
        }
      }
    }
    async function launch() {
      const program = await invoke<Program | null>("take_simulator_launch");
      if (!program || disposed) return;
      loadedRevision = null;
      setMessage(opening);
      clearTimeout(timer);
      timer = setTimeout(() => fail("Unity startup timeout"), 180000);
      if (running && bridge) {
        await bridge.request("STOP", {}, running);
        running = null;
        sound.stop();
      }
      if (disposed) return;
      pending = program;
      if (bridge) {
        if (ready) await bridge.request("RESET");
        return prepare();
      }
      const sessionId = crypto.randomUUID();
      const info = await invoke<Host>("start_simulator_host", { sessionId, parentOrigin: location.origin });
      if (disposed || !frame.current?.contentWindow) {
        void invoke("stop_simulator_host", { sessionId });
        return;
      }
      host = info;
      bridge = new SimulatorAdapter(frame.current.contentWindow, info.origin, info.session_id, event);
      frame.current.src = info.url + "#" + new URLSearchParams({ parentOrigin: location.origin, sessionId });
    }
    function hello() {
      // READY is also sent spontaneously. HELLO replays it for a late listener.
      const current = bridge;
      if (current && !ready) void current.request("HELLO", {}, null, 180000).catch(err => {
        if (!ready && bridge === current) fail(err);
      });
    }
    const element = frame.current!;
    element.addEventListener("load", hello);
    timer = setTimeout(() => fail("Unity startup timeout"), 180000);
    const subscription = player.listen("simulator-run", () => enqueue(launch));
    void subscription.then(() => enqueue(launch)).catch(fail);
    void sound.unlock().catch(() => { if (!disposed) setMuted(true); });
    function close() {
      disposed = true;
      element.removeEventListener("load", hello);
      disconnect();
      sound.dispose();
    }
    window.addEventListener("pagehide", close);
    return () => {
      window.removeEventListener("pagehide", close);
      close();
      void subscription.then(unlisten => unlisten()).catch(() => {});
    };
  }, [audio]);

  return <main className="fixed inset-0 bg-[#231f20] text-white">
    <iframe ref={frame} title="Unity KidBright board" className="block w-full h-full border-0"
      sandbox="allow-scripts allow-same-origin" allow="autoplay" />
    {message && <div className="absolute inset-0 grid place-content-center text-center bg-[#151a23] p-8">
      <p role={message === opening ? "status" : "alert"} className="max-w-lg text-lg leading-relaxed">{message}</p>
      {message !== opening && <button className="mt-6 justify-self-center rounded-lg bg-teal-700 px-5 py-2"
        onClick={() => void getCurrentWindow().close()}>กลับไปที่ IDE</button>}
    </div>}
    {!message && muted && <button className="absolute top-3 left-1/2 -translate-x-1/2 rounded bg-black/75 px-3 py-2"
      onClick={() => void audio.unlock().then(() => setMuted(false)).catch(() => setMuted(true))}>เปิดเสียง</button>}
  </main>;
}
