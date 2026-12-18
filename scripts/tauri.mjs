import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:net';
import { fileURLToPath } from 'node:url';

const args = process.argv.slice(2);
// Leave builds, custom CLI configurations and other platforms to Tauri.
if (process.platform !== 'win32' || args.length !== 1 || args[0] !== 'dev') {
  await import('@tauri-apps/cli/tauri.js');
} else {
  await desktopDev();
}

async function desktopDev() {
  const root = fileURLToPath(new URL('../', import.meta.url));
  const id = createHash('sha256').update(root.toLowerCase()).digest('hex').slice(0, 20);
  // A named pipe disappears on process exit, even after an interrupted build.
  const lock = createServer(socket => socket.end());
  try {
    lock.listen(String.raw`\\.\pipe\vibekidbright-dev-${id}`);
    await once(lock, 'listening');
  } catch (error) {
    if (error.code !== 'EADDRINUSE') throw error;
    console.log('vibeKidbright กำลังทำงานอยู่ใน Terminal อื่น หากต้องการเริ่มใหม่ ให้กด Ctrl+C ใน Terminal เดิมก่อน');
    return;
  }

  let vite;
  try {
    // Bind first so a busy port never sends the privileged webview to another app.
    const { createServer } = await import('vite');
    vite = await createServer({ server: { host: 'localhost', strictPort: false } });
    await vite.listen();
    const port = vite.httpServer.address().port;
    const devUrl = `http://localhost:${port}`;
    console.log(`vibeKidbright dev: ${devUrl}`);
    const config = JSON.stringify({ build: { beforeDevCommand: null, devUrl } });
    const cli = fileURLToPath(new URL('../node_modules/@tauri-apps/cli/tauri.js', import.meta.url));
    const child = spawn(process.execPath, [cli, 'dev', '--config', config], { stdio: 'inherit' });
    const [code, signal] = await once(child, 'exit');
    process.exitCode = code ?? (signal === 'SIGINT' ? 0 : 1);
  } finally {
    lock.close();
    await vite?.close();
  }
}
