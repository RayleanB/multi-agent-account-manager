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

// 桌面图标恢复聊天页（方案1：单任务）。
// Tauri 生成的 MainActivity 默认 launchMode=singleTask，点桌面图标时
// 系统把主任务拉到前台并清掉 MainActivity 上方的 Activity，账号聊天页
// 被销毁、只能从首页重载。改成 singleTop 后，启动意图只把整个任务
// 拉回前台，栈顶的账号页原样保留、网页不重载，最近任务也只有一张
// 卡片。gen/android 由 android init 生成、不入库，所以在这里给生成的
// AndroidManifest.xml 与 MainActivity.kt 打补丁，幂等。
const genManifestPath = new URL(
  "../src-tauri/gen/android/app/src/main/AndroidManifest.xml",
  import.meta.url,
);
if (existsSync(genManifestPath)) {
  const manifest = readFileSync(genManifestPath, "utf8");
  // 只改 MainActivity 那一个 <activity> 标签内的 launchMode。
  const patchedManifest = manifest.replace(
    /<activity\b[^>]*android:name="(?:\.MainActivity|[^"]*\.MainActivity)"[^>]*>/,
    (tag) =>
      /android:launchMode="[^"]*"/.test(tag)
        ? tag.replace(/android:launchMode="[^"]*"/, 'android:launchMode="singleTop"')
        : tag.replace(/>$/, ' android:launchMode="singleTop">'),
  );
  const mainTag = patchedManifest.match(
    /<activity\b[^>]*android:name="(?:\.MainActivity|[^"]*\.MainActivity)"[^>]*>/,
  )?.[0];
  if (!mainTag || !mainTag.includes('android:launchMode="singleTop"')) {
    throw new Error("sync-android-resources: cannot patch MainActivity launchMode");
  }
  if (patchedManifest !== manifest) {
    writeFileSync(genManifestPath, patchedManifest);
  }
}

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
  const marker = "diehao-launcher-restore-v2";
  let original = readFileSync(mainActivityPath, "utf8");
  // 去掉旧版双任务补丁（若生成目录是旧的），再注入新版。
  original = original.replace(
    /\n\s*\/\/ diehao-launcher-restore:[\s\S]*?\n\s*\}\n(?=\})/,
    "\n",
  );
  if (!original.includes(marker)) {
    const injection = `
    // ${marker}: see scripts/sync-android-resources.mjs
    override fun onNewIntent(intent: android.content.Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        // 账号页与主界面同栈：启动意图到达主界面而账号页还存活时，
        // 把已有的账号页 reorder 回栈顶，不新建、不重载网页。
        if (intent.action == android.content.Intent.ACTION_MAIN &&
            AccountSessionCoordinator.hasLiveActivity()
        ) {
            startActivity(
                android.content.Intent(this, AccountWebActivity::class.java)
                    .addFlags(
                        android.content.Intent.FLAG_ACTIVITY_REORDER_TO_FRONT or
                            android.content.Intent.FLAG_ACTIVITY_SINGLE_TOP,
                    ),
            )
        }
    }

    override fun onResume() {
        super.onResume()
        // 个别桌面启动器不带 RESET_TASK_IF_NEEDED，会在账号页上方
        // 新建一个重复 MainActivity；它不是任务根且账号页存活时
        // 立刻 finish，露出下面原样的聊天页。冷启动/停在首页时
        // hasLiveActivity() 为 false，不受影响。
        if (!isTaskRoot &&
            intent?.action == android.content.Intent.ACTION_MAIN &&
            AccountSessionCoordinator.hasLiveActivity()
        ) {
            finish()
        }
    }
`;
    const patched = original.replace(/\}\s*$/, `${injection}}\n`);
    if (patched === original) {
      throw new Error("sync-android-resources: cannot patch MainActivity.kt");
    }
    writeFileSync(mainActivityPath, patched);
  } else if (original !== readFileSync(mainActivityPath, "utf8")) {
    writeFileSync(mainActivityPath, original);
  }
}
