# macOS สำหรับ KidBright32

## ติดตั้งจาก Release

1. เลือก DMG สำหรับ Apple Silicon (arm64) และไฟล์ `SHA256SUMS-macos.txt` ของรุ่นเดียวกันจากหน้า Releases ตรวจด้วย `shasum -a 256 -c SHA256SUMS-macos.txt` ในโฟลเดอร์ที่ดาวน์โหลด
2. เปิด DMG ลากแอปไป Applications ถอดดิสก์ แล้วเปิดแอปจาก Applications ถ้า Gatekeeper ปฏิเสธ ให้ตรวจที่มาและลายเซ็นของแพ็กเกจกับผู้เผยแพร่
3. ทดลอง Simulator ได้ก่อนติดตั้ง SDK เปิดโฟลเดอร์ที่มี CMakeLists.txt และไฟล์คู่ `simulation/main.sim.js` ที่สร้างจาก IDE กด Run Sim เมื่อแก้เฟิร์มแวร์ให้สร้างไฟล์คู่ใหม่และตรวจรับ Diff ก่อนกดซ้ำ
4. การลงบอร์ดต้องมี Xcode Command Line Tools (`xcode-select --install`) และ Python 3.10 ขึ้นไปที่ตรงกับ CPU แนะนำ 3.12 เปิด Setup / Repair ESP-IDF แล้วเลือกติดตั้งสำหรับ Mac ต้องมีอินเทอร์เน็ตและพื้นที่สำรองตามตัวเลือกในแอป
5. เก็บ SDK และโปรเจกต์สำหรับ Build ไว้ในพาธไม่มีช่องว่าง เช่น `~/esp` ตำแหน่ง SDK เริ่มต้นอยู่ใต้ `~/.vibekidbright/toolchain/macos/arm64/` หากมี SDK อยู่แล้วเลือก Manual Path ทั้ง framework และ tools เช่น `~/.espressif` ถ้าอ่านไฟล์ไม่ได้ให้ตรวจ Files and Folders ใน Privacy & Security
6. เสียบบอร์ดด้วยสาย USB ที่ส่งข้อมูลได้ กด Refresh Ports เลือก `/dev/cu.*` ของบอร์ด กด Build & Flash แล้วเปิด Serial Monitor ที่ baud rate ตรงกับเฟิร์มแวร์ หากพอร์ตไม่ปรากฏให้ตรวจสายและไดรเวอร์ USB Serial ของชิปบนบอร์ด

## สิ่งที่ต้องตรวจบน Mac

| ส่วน | เส้นทางบน macOS |
|---|---|
| แอป | React, Vite, Tauri 2 และ WKWebView ใช้ไฟล์ที่ build ใน dist ตัวติดตั้ง WebView2 ใช้เฉพาะ Windows |
| Simulator | Unity WebGL/WASM และ JS-Interpreter จาก simulator-assets ผ่าน HTTP loopback ที่จำกัด session และ origin หน้าต่าง Tauri รับโปรแกรมจาก IDE รอ READY, PROGRAM_LOADED และ RUN_STARTED |
| ESP-IDF | git และ idf_tools.py ติดตั้ง v5.5.4 สำหรับ esp32 แยก CPU ตรวจ Python venv ใน bin, dependencies, idf.py, CMake, Ninja และ xtensa-esp32-elf-gcc |
| คำสั่ง | เริ่มจาก override VIBEKIDBRIGHT_IDF_PATH และ VIBEKIDBRIGHT_TOOLS_PATH แล้วตรวจ Manual Path, SDK ที่ IDE จัดการ, IDF_PATH และ IDF_TOOLS_PATH ใน environment, runtime และ resources ตามลำดับ เปิดจาก Finder อาจไม่มี shell environment จึงแนะนำ Manual Path |
| Build | ส่งอาร์กิวเมนต์ตรงให้ Python ของ SDK ด้วย environment จาก idf_tools.py export เส้นทาง Windows ที่ใช้ COM, Scripts/python.exe, cmd /C และ ZIP ไม่ใช้ในการติดตั้งและ Build บน Mac คำสั่ง shell ของ Vibe Coder ใช้ sh บน Unix |
| พอร์ต | serialport แสดง cu ก่อน tty ชื่อเดียวกัน กรอง Bluetooth Incoming และ debug-console |
| Dependencies | SQLite แบบ bundled, fastembed และ ort-sys 2.0.0-rc.9 มีรายการ ONNX Runtime 1.20 ทั้ง arm64 และ x86_64 ใน dist.txt ของ crate ต้องยืนยันการดาวน์โหลด ลิงก์และรันจริงบนแต่ละ CPU |

workflow ใช้ macos-15 และบันทึก sw_vers รวมถึง Xcode ของ runner ใน log ค่า minimumSystemVersion ใน config เป็นค่าใน bundle เท่านั้น ยังไม่ได้ยืนยันรุ่น macOS ต่ำสุดที่ใช้งานได้จริง Intel มีงานตรวจ SDK แยก ยังไม่ประกาศรองรับแพ็กเกจของ checkout นี้

## Build สำหรับทดสอบบน Apple Silicon

ใช้ Git checkout, Node 22.12 ขึ้นไปในสาย 22, Rust stable และ Xcode พร้อมเครื่องมือที่ Tauri ต้องใช้ ถ้าใช้ source ZIP ที่ไม่มี .git ให้รัน `git init` ในโฟลเดอร์ที่แตกไฟล์ก่อน เนื่องจาก check:public ใช้ git ls-files

```sh
sw_vers
uname -m
xcodebuild -version
rustup target add aarch64-apple-darwin
npm ci
npm test
npm run test:simulator
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib
APPLE_SIGNING_IDENTITY=- npm run tauri build -- --ci --target aarch64-apple-darwin --bundles dmg -- --locked
bash scripts/verify-macos-dmg.sh src-tauri/target/aarch64-apple-darwin/release/bundle/dmg/*.dmg
```

สคริปต์ตรวจ DMG คัดลอก .app ไปยังโฟลเดอร์ชั่วคราว ถอดดิสก์ ตรวจสถาปัตยกรรมและลายเซ็น เปิดแอปและตรวจ process เมื่อครบ 15 วินาที ใช้บนเครื่องทดสอบและปิดแอปเมื่อเสร็จ การทดสอบ firmware แยกใช้คำสั่งต่อไปนี้บนเครื่องทดสอบซึ่งยังไม่มี SDK ในตำแหน่งนั้น

```sh
cargo run --locked --manifest-path src-tauri/Cargo.toml --example macos-idf-smoke -- "$HOME/.vibekidbright/toolchain" "$(mktemp -d)/firmware"
```

## Release

- รัน Build macOS Installer ผ่าน Actions หรือ push สาขาทดสอบชื่อ `ci/macos-arm64-*` รับ DMG ทดสอบแบบ ad hoc พร้อม SHA-256 และ build-host.txt จาก artifact `macOS-arm64-<commit>` งาน install ดาวน์โหลดไฟล์จาก build ไปตรวจบน runner แยก งาน native-idf-check ติดตั้ง SDK และ build firmware สองตัวอย่าง ตรวจ Intel เพิ่มด้วย workflow macOS ESP-IDF firmware integration โดยเลือก include_intel
- ใช้ไฟล์ Knowledge ที่ตรวจสอบและเก็บใน repo เดียวกับโค้ด ตรวจเวอร์ชัน package.json, package-lock.json, Cargo.toml, Cargo.lock และ tauri.conf.json ให้ตรงกัน เตรียม docs/releases/<version>.md และใช้ tag ใหม่ v<version> เฉพาะเมื่อพร้อมสร้าง draft ห้ามย้าย tag ที่แจกแล้ว
- ต้องใช้บัญชี Apple Developer พร้อม Developer ID Application และ private key ที่ export เป็น .p12 ตั้งค่า APPLE_CERTIFICATE (Base64), APPLE_CERTIFICATE_PASSWORD, APPLE_SIGNING_IDENTITY และ KEYCHAIN_PASSWORD ใน GitHub Secrets เพิ่ม APPLE_ID, APPLE_ID_PASSWORD (app-specific password) และ APPLE_TEAM_ID สำหรับ notarytool ตัว workflow ส่งรหัสให้ Tauri ผ่าน APPLE_PASSWORD เฉพาะขั้นลงนาม
- เมื่อข้อมูลครบและ build จาก tag จะลงนาม ส่ง notarization และ staple DMG ตรวจ stapler, codesign และ Gatekeeper ก่อนแนบไฟล์ใน draft หากข้อมูลไม่ครบจะมีเพียง artifact ทดสอบ อย่าเผยแพร่ไฟล์ ad hoc ให้ผู้ใช้ทั่วไป
- ก่อน Publish ให้ดาวน์โหลดไฟล์ draft ผ่านเบราว์เซอร์บน Mac สะอาด บันทึก sw_vers, uname -m และ SHA-256 ทดสอบเปิดแอป เปิดโปรเจกต์ Run Sim กด SW2 ตรวจ LED กดซ้ำหลังสร้างไฟล์คู่ใหม่ ปิดหน้าต่างและทดสอบโปรเจกต์ไม่มีไฟล์คู่ ติดตั้ง ESP-IDF จากหน้า Setup และเปิดแอปใหม่ ตรวจ Build & Flash และรับข้อความ Serial จากบอร์ดจริงเมื่อมี บันทึกแยกจากผลรันอัตโนมัติ

เอกสารอ้างอิง [Tauri macOS signing](https://v2.tauri.app/distribute/sign/macos/) และ [DMG](https://v2.tauri.app/distribute/dmg/)
