import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";

const source = new URL("../src-tauri/icons/android/", import.meta.url);
const destination = new URL("../src-tauri/gen/android/app/src/main/res/", import.meta.url);
const configPath = new URL("../src-tauri/tauri.conf.json", import.meta.url);
const { productName } = JSON.parse(readFileSync(configPath, "utf8"));
const zhAppLabel = (productName || "叠号").replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
const enAppLabel = "Diehao";

cpSync(source, destination, { recursive: true });

const stringsPath = new URL("values/strings.xml", destination);
const strings = readFileSync(stringsPath, "utf8");
const replaceLabels = (xml, label) =>
  xml.replace(
    /(<string name="(?:app_name|main_activity_title)">)[^<]*(<\/string>)/g,
    (_match, openingTag, closingTag) => `${openingTag}"${label}"${closingTag}`,
  );

const defaultStrings = replaceLabels(strings, enAppLabel);
if (defaultStrings !== strings) {
  writeFileSync(stringsPath, defaultStrings);
}

const zhDir = new URL("values-zh/", destination);
mkdirSync(zhDir, { recursive: true });
const zhStringsPath = new URL("strings.xml", zhDir);
writeFileSync(zhStringsPath, replaceLabels(strings, zhAppLabel));

// 桌面图标恢复聊天页：生成的 MainActivity 是 singleTask，点桌面图标时
// 系统把主任务拉到前台并投递 onNewIntent。账号页在独立任务
// (AccountWebActivity singleTask + 独立 taskAffinity) 中存活时，
// 在 onNewIntent 里把账号任务拉回前台，网页不重载；无存活账号页
// (停在首页/群聊) 时什么都不做。gen/android 由 android init 生成、
// 不入库，所以在这里给生成的 MainActivity.kt 打补丁，幂等。
const javaRoot = new URL("../src-tauri/gen/android/app/src/main/java/", import.meta.url);
const findMainActivity = (dir) => {
  if (!existsSync(dir)) return null;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const child = new URL(entry.name + (entry.isDirectory() ? "/" : ""), dir);
    if (entry.isDirectory()) {
      const found = findMainActivity(child);
      if (found) return found;
    } else if (entry.name === "MainActivity.kt") {
      return child;
    }
  }
  return null;
};
const mainActivityPath = findMainActivity(javaRoot);
if (mainActivityPath) {
  const marker = "diehao-launcher-restore";
  const original = readFileSync(mainActivityPath, "utf8");
  if (!original.includes(marker)) {
    const injection = `
    // ${marker}: see scripts/sync-android-resources.mjs
    override fun onNewIntent(intent: android.content.Intent) {
        super.onNewIntent(intent)
        if (AccountSessionCoordinator.hasLiveActivity()) {
            startActivity(
                android.content.Intent(this, AccountWebActivity::class.java)
                    .addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK),
            )
        }
    }
`;
    const patched = original.replace(/\}\s*$/, `${injection}}\n`);
    if (patched === original) {
      throw new Error("sync-android-resources: cannot patch MainActivity.kt");
    }
    writeFileSync(mainActivityPath, patched);
  }
}
