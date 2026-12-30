import assert from "node:assert/strict";
import fs from "node:fs";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../lib/__tests__/ts-json-hook.mjs";

registerHooks(tsJsonHook);

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const UI_SRC_DIR = path.resolve(__dirname, "..", "..");
const LOCALES_DIR = path.join(UI_SRC_DIR, "locales");
const REPO_ROOT = path.resolve(UI_SRC_DIR, "..", "..", "..", "..");
const PROFILES_DIR = path.join(REPO_ROOT, "docs", "profile");
const TAURI_SRC_DIR = path.join(REPO_ROOT, "apps", "desktop", "src-tauri", "src");

const i18n = await import(pathToFileURL(path.resolve(__dirname, "..", "core.ts")).href);

const LOCALES = ["zh-CN", "zh-TW", "ja", "ko", "en"];
const SHARDS = [
  "shell",
  "chrome",
  "reader",
  "views-main",
  "views-ai",
  "settings-core",
  "settings-sub",
];

const VALID_PLURAL_CATEGORIES = new Set(["zero", "one", "two", "few", "many", "other"]);

// High-frequency PRC Simplified-only characters verified not to exist in Big5
// (plus unambiguous PRC-only forms `体万与么`). Zero false positives on valid zh-TW.
const SC_ONLY_FOR_ZHTW = new Set(
  "个为义习书买乱争亏产亲亿仅从仓仪们众会伞伟传伤伦伪侠侣侦侧侨俩俭债倾偿储兑兰关兴养兽冈写军农决冻凤凭凯击凿刘则刚创删剂剑剧劝办务动励劲劳势勋汇匮区医华协单卖卢卫厅历厉压厌厕厢厦厨县双发变叙叠叹叽吓吗启员呛呜哑响哗哟唤啮啸喷嘘嘱严嚣国图圆场块坚坛坝坞坟坠垒垦垫报尘壮声壳壶处备头夹夺奋奖奥妇妈娄娇娱婴孙学孪实宠审宪宽宾寝对寻导寿将尔尝尴尽层届属屡岁岂岗岛峡币帅师帐带帮广庆库应庙庞废开弃张弥弯弹强归当录彻径忆忧态总恋恒恳恶恼悬悯惧惨惩惫惬惭惯懒戏战执扩扫扬护担拦拧拨择挚损捡换掷搀搁搂搅携摄摆摊撑攒敌敛数斋斩断无旧时显晓晕暂术杀杂权杨枢枣枪枫柠标栈栋栏树样档桥梦检横樱橱欢欧残毁毕氢汉汤汹沟沧沪泪泽浇浊测济浑浓浅浆涤涧涨涩涛涝润渔渗湾湿溃溅滞满滤滥滨滩潜灯灵灿灾炉点炼炽烂烃烁烧烫热焕焖营爱爷墙牍牵牺犊犹状狈狭狮独狱猎猪猫献玛环现琐电画畅畴疗疟疯疡痈痉痪瘪瘫瘾皱监盘瞒瞩矫矿码砖砚砾础硕碍碱礼视祯祸禅积称稳穷窃窍窑窜窝窥竞笔笋笺笼筛筹签简篮类粮紧纠红纤约级纪纬纯纳纵纷纸纹纺纽线练组绅细织终绊绍经绑绒结绕绘给络绝绞统绢绣继绩绪续绮绯绰绳维绵绷综绿缀缅缆缓缔编缘缚缝缩缴罗罚罢羁羟翘耸耻职联聪肃肠肤肾胀胁胆脉胫脱腻腾舆舰舱艳艺节芦芜苇苍苏茎荣荤荧药莱莲获莹萧萨葱蒋蓝蔼蕴虽虾蚀蚂蚁蛎蛊蛮蛰蜗蝇蝉补衬袄袜袭装裤见观规觅览觉觊计订讣认讥讨让训议讯记讲讳讶许讹论讼讽设访诀证评诅识诈诉诊词译试诗诚话诞询该详语误说诵请诸诺读诽课谁调谅谈谊谋谍谎谐谓谚谜谢谣谤谦谨谬谭谱贝贞负贡财责贤败账货质贩贪贫贬购贮贯贰贱贴贵贷贸费贺贼贾贿赁资赋赌赏赐赔赖赚赛赞赠赡赢赣赵趋跃践跻踪躯车轧轨轩转轮软轰轻载较辅辆辈辉辑输辖辞辩辫边辽达迁过迈运还这进远违连迟迹选逊递逻遗遥邓邮邻郑释鉴针钉钓钙钝钞钟钠钢钥钦钧钨钩钮钱钳钻钾铁铂铃铅铆铜铝铭铬银铸铺链销锁锅锋锌锐锚锡锤锦键锯锰锲锻镀镇镜长门闩闪闭问闯闰闲间闷闸闹闺闻闽阀阁阅阉阎阐阔队阳阴阵阶际陆陈险随隐隶难雏雾霁韦韧韩韵页顶顷项顺须顽顾顿颁颂预颅领颇颈颊频颗题额颜颠颤风飘飞饥饭饮饰饱饲饵饶饺饼饿馁馆馈馋馏马驭驯驰驱驳驴驶驻驼驾骂骄骆骇验骏骑骗骚骤鬓鱼鲁鲜鲤鲸鸟鸡鸣鸦鸭鸿鸽鹅鹊鹏鹤鹰麦齐齿龄龙龚龟体万与么"
);

// High-frequency PRC Simplified-only characters verified not to exist in JIS X 0208 (cp932).
// Valid Japanese Shinjitai (国, 学, 体, 会, 変, 発, 読, 選, etc.) are intentionally excluded.
const SC_ONLY_FOR_JA = new Set(
  "为义习书买亏产亲亿仅仓仪们众优伙伞伟传伤伦伪佣侣侦侧侨俩俭债倾偿储兑兰关兴养兽冈军农冻凤凯击凿划刘则刚创删剂剑剧劝办务动劲劳势勋汇匮华协单卖卢卫厅历厉压厌厕厢县发变叠叹叽吓吗吨启员呛呜哑响哗哟唤啮啸喷严嚣图圆圣场块坚坛坝坞坟坠垒垦垫垮报尘壳壶处备复头夹夺奋奖妇妈娄娇娱婴孙孪宁实宠审宪宽宾对寻导尔尝尴层岁岂岗岛岭币帅师帐带帮庆库应庙庞废开异张弹强归录彻忆忧怀态总恳恶恼悬悯惊惩惫惬惭惯懒戏战扑执扩扫扬扰护拦拧拨择挚损捡换掷搀搁搂搅摄摆摊撑攒敌敛斋斩时显晓晕暂术杀杂权杨极构枣枪枫柜柠标栈栋栏树样桥检榨樱橱欢毁毕氢氧氮氯汉污汤汹沟沧沪泽洁洼浇浊测济浑浓浆涤涧涨涩涝润涉涂渔渗溃溅满滤滥滨滩灵灶灿灾炼炽烂烃烁烧烫热焕焖焊营爱爷墙牍牵牺犊狈狮狱猎玛环现琐电畅疗疟疯疡痈痉痪痹瘪瘫瘾皱监盘瞒瞩矫矿码砖砚砾础硕确碱视祯祸离种积稳穷窍窑窜窝窥竞笔笺笼筛筹签简篮篱类紧纠红纤约级纪纬纯纳纵纷纸纹纺纽线练组绅细织终绊绍经绑绒结绕绘给络绝绞统绢绣继绩绪续绮绯绰绳维绵绷综绿缀缅缆缓缔编缘缚缝缩缴罗罚罢羁羟翘耸职联聪肃肠肤肮肾胀胁胜胫腊腻腾舆舰舱艳艺节芜苇苍苏茧荣荤荧药莲获莹萧萨蓝蔼蕴虽虾蚀蚂蚁蚜蛊蛰蜗蝇蜡补衬袄袜袭裤见观规觅览觉觊计订讣认讥讨让训议讯记讲讳讶许讹论讼讽设访诀证评诅识诈诉诊词译试诗诚话诞询该详语误说诵请诸诺读诽课谁调谅谈谊谋谍谎谐谓谚谜谢谣谤谦谨谬谭谱贝贞负贡财责贤败账货质贩贪贫贬购贮贯贰贱贴贵贷贸费贺贼贾贿赁资赋赌赏赐赔赖赚赛赞赠赡赢赣赵趋跃跻车轧轨轩转轮软轰轻载较辅辆辈辉辑输辖辩辫边辽达迁过迈运还这进远违连迟适选逊递逻遗邓邮邻郑释鉴针钉钓钙钝钞钟钠钢钥钦钧钨钩钮钱钳钻钾铁铂铃铅铆铜铝铭铬银铸铺链销锁锅锋锌锐锚锡锤锦键锯锰锲锻镀镇镜长门闩闪闭问闯闰闲间闷闸闹闺闻闽阀阁阅阉阎阐阔队阳阴阵阶际陆陈险隐难雏雾霁韦韧韩页顶顷项顺须顽顾顿颁颂预颅领颇颈颊频颗题额颜颠颤风飘飞饥饭饮饰饱饲饵饶饺饼饿馁馆馈馋馏马驭驯驰驱驳驴驶驻驼驾骂骄骆骇验骏骑骗骚骤鬓鱼鲁鲜鲤鲸鸟鸡鸣鸦鸭鸿鸽鹅鹊鹏鹤鹰齐齿龄龙龚龟么"
);

/**
 * Parses top-level JSON object keys directly from raw text so duplicate keys
 * (which `JSON.parse` silently overwrites) are deterministically detected.
 */
function findDuplicateTopLevelJsonKeys(raw) {
  const duplicates = [];
  const seen = new Set();
  let i = 0;
  let depth = 0;

  function skipWs() {
    while (i < raw.length && /\s/.test(raw[i])) i += 1;
  }

  function readString() {
    const start = i;
    i += 1; // opening quote
    while (i < raw.length) {
      if (raw[i] === "\\") {
        i += 2;
        continue;
      }
      if (raw[i] === '"') {
        i += 1;
        return JSON.parse(raw.slice(start, i));
      }
      i += 1;
    }
    throw new SyntaxError("Unterminated JSON string");
  }

  while (i < raw.length) {
    skipWs();
    if (i >= raw.length) break;
    const ch = raw[i];
    if (ch === "{") {
      depth += 1;
      i += 1;
      continue;
    }
    if (ch === "}") {
      depth -= 1;
      i += 1;
      continue;
    }
    if (ch === "[") {
      depth += 1;
      i += 1;
      continue;
    }
    if (ch === "]") {
      depth -= 1;
      i += 1;
      continue;
    }
    if (ch === '"') {
      const str = readString();
      skipWs();
      if (depth === 1 && raw[i] === ":") {
        if (seen.has(str)) duplicates.push(str);
        seen.add(str);
      }
      continue;
    }
    i += 1;
  }
  return duplicates;
}

function findMatchingBrace(text, openIdx) {
  let depth = 0;
  for (let i = openIdx; i < text.length; i += 1) {
    if (text[i] === "{") depth += 1;
    else if (text[i] === "}") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function inspectTemplate(template) {
  let depth = 0;
  for (let i = 0; i < template.length; i += 1) {
    if (template[i] === "{") depth += 1;
    else if (template[i] === "}") {
      depth -= 1;
      if (depth < 0) return { balanced: false, vars: new Set(), plurals: [], weirdExprs: [] };
    }
  }
  if (depth !== 0) return { balanced: false, vars: new Set(), plurals: [], weirdExprs: [] };

  const vars = new Set();
  const plurals = [];
  const weirdExprs = [];

  function walk(text) {
    let i = 0;
    while (i < text.length) {
      if (text[i] !== "{") {
        i += 1;
        continue;
      }
      const closeIdx = findMatchingBrace(text, i);
      const expr = text.slice(i + 1, closeIdx);
      const pluralMatch = /^\s*([a-zA-Z0-9_]+)\s*,\s*plural\s*,([\s\S]*)$/.exec(expr);
      if (pluralMatch) {
        const varName = pluralMatch[1];
        vars.add(varName);
        const body = pluralMatch[2];
        const categories = [];
        let j = 0;
        let malformed = false;
        while (j < body.length) {
          while (j < body.length && /\s/.test(body[j])) j += 1;
          if (j >= body.length) break;
          const ks = j;
          while (j < body.length && !/[\s{]/.test(body[j])) j += 1;
          const selector = body.slice(ks, j);
          while (j < body.length && /\s/.test(body[j])) j += 1;
          if (body[j] !== "{") {
            malformed = true;
            break;
          }
          const closeCase = findMatchingBrace(body, j);
          if (closeCase < 0) {
            malformed = true;
            break;
          }
          categories.push(selector);
          walk(body.slice(j + 1, closeCase));
          j = closeCase + 1;
        }
        plurals.push({ varName, categories, malformed });
      } else {
        const trimmed = expr.trim();
        if (/^[a-zA-Z0-9_]+$/.test(trimmed)) {
          vars.add(trimmed);
        } else {
          weirdExprs.push(expr);
        }
      }
      i = closeIdx + 1;
    }
  }

  walk(template);
  return { balanced: true, vars, plurals, weirdExprs };
}

function loadAllLocaleShards() {
  const result = {};
  for (const locale of LOCALES) {
    result[locale] = {};
    for (const shard of SHARDS) {
      const filePath = path.join(LOCALES_DIR, locale, `${shard}.json`);
      const raw = fs.readFileSync(filePath, "utf8");
      result[locale][shard] = {
        filePath,
        raw,
        data: JSON.parse(raw),
      };
    }
  }
  return result;
}

function stripTsComments(src) {
  let out = "";
  let i = 0;
  let state = "code"; // code | sq | dq | tpl | lineComment | blockComment
  while (i < src.length) {
    const ch = src[i];
    const next = src[i + 1];
    if (state === "code") {
      if (ch === "/" && next === "/") {
        state = "lineComment";
        out += "  ";
        i += 2;
        continue;
      }
      if (ch === "/" && next === "*") {
        state = "blockComment";
        out += "  ";
        i += 2;
        continue;
      }
      if (ch === "'") {
        state = "sq";
        out += ch;
        i += 1;
        continue;
      }
      if (ch === '"') {
        state = "dq";
        out += ch;
        i += 1;
        continue;
      }
      if (ch === "`") {
        state = "tpl";
        out += ch;
        i += 1;
        continue;
      }
      out += ch;
      i += 1;
    } else if (state === "lineComment") {
      if (ch === "\n") {
        state = "code";
        out += "\n";
      } else {
        out += " ";
      }
      i += 1;
    } else if (state === "blockComment") {
      if (ch === "*" && next === "/") {
        state = "code";
        out += "  ";
        i += 2;
        continue;
      }
      out += ch === "\n" ? "\n" : " ";
      i += 1;
    } else if (state === "sq") {
      out += ch;
      if (ch === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (ch === "'" || ch === "\n") state = "code";
      i += 1;
    } else if (state === "dq") {
      out += ch;
      if (ch === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (ch === '"' || ch === "\n") state = "code";
      i += 1;
    } else if (state === "tpl") {
      out += ch;
      if (ch === "\\" && i + 1 < src.length) {
        out += next;
        i += 2;
        continue;
      }
      if (ch === "`") state = "code";
      i += 1;
    }
  }
  return out;
}

function walkFiles(dir, predicate, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      walkFiles(fullPath, predicate, out);
    } else if (predicate(fullPath, entry.name)) {
      out.push(fullPath);
    }
  }
  return out;
}

test("All 35 locale JSON shards parse cleanly with 0 duplicate keys and 0 empty/whitespace values", () => {
  const problems = [];
  let fileCount = 0;

  for (const locale of LOCALES) {
    for (const shard of SHARDS) {
      fileCount += 1;
      const filePath = path.join(LOCALES_DIR, locale, `${shard}.json`);
      assert.ok(fs.existsSync(filePath), `Missing locale shard file: ${filePath}`);
      const raw = fs.readFileSync(filePath, "utf8");
      const dupes = findDuplicateTopLevelJsonKeys(raw);
      if (dupes.length > 0) {
        problems.push(`${locale}/${shard}.json duplicate keys: ${dupes.join(", ")}`);
      }
      const parsed = JSON.parse(raw);
      assert.equal(
        typeof parsed === "object" && parsed !== null && !Array.isArray(parsed),
        true,
        `${locale}/${shard}.json must be a flat JSON object`
      );
      const entries = Object.entries(parsed);
      if (entries.length === 0) {
        problems.push(`${locale}/${shard}.json is empty`);
      }
      for (const [key, value] of entries) {
        if (typeof value !== "string" || value.trim().length === 0) {
          problems.push(`${locale}/${shard}.json:${key} has empty/non-string value: ${JSON.stringify(value)}`);
        }
      }
    }
  }

  assert.equal(fileCount, 35, "Expected exactly 5 locales x 7 shards = 35 JSON files");
  assert.deepEqual(problems, []);
});

test("100% exact key parity across all 5 locales per shard and 0 cross-shard duplicate keys", () => {
  const loaded = loadAllLocaleShards();
  const problems = [];

  for (const locale of LOCALES) {
    const seenInLocale = new Map();
    for (const shard of SHARDS) {
      for (const key of Object.keys(loaded[locale][shard].data)) {
        if (seenInLocale.has(key)) {
          problems.push(
            `Cross-shard duplicate in ${locale}: "${key}" in both ${seenInLocale.get(key)} and ${shard}`
          );
        } else {
          seenInLocale.set(key, shard);
        }
      }
    }
  }

  for (const shard of SHARDS) {
    const canonicalKeys = new Set(Object.keys(loaded["zh-CN"][shard].data));
    for (const locale of LOCALES.slice(1)) {
      const localeKeys = new Set(Object.keys(loaded[locale][shard].data));
      for (const key of canonicalKeys) {
        if (!localeKeys.has(key)) {
          problems.push(`Missing key in ${locale}/${shard}.json: ${key}`);
        }
      }
      for (const key of localeKeys) {
        if (!canonicalKeys.has(key)) {
          problems.push(`Extra key in ${locale}/${shard}.json: ${key}`);
        }
      }
    }
  }

  assert.deepEqual(problems, []);
});

test("100% exact placeholder and plural variable parity, balanced braces, and valid Intl.PluralRules evaluation (0, 1, 2, 5)", () => {
  const loaded = loadAllLocaleShards();
  const problems = [];
  const counts = [0, 1, 2, 5];

  const translators = Object.fromEntries(
    LOCALES.map((locale) => [locale, i18n.createTranslator(locale)])
  );

  for (const shard of SHARDS) {
    const zhShard = loaded["zh-CN"][shard].data;
    for (const key of Object.keys(zhShard)) {
      const baseMeta = inspectTemplate(zhShard[key]);
      if (!baseMeta.balanced) {
        problems.push(`Unbalanced braces in zh-CN/${shard}:${key}`);
        continue;
      }
      const baseVarsSig = [...baseMeta.vars].sort().join(",");

      for (const locale of LOCALES) {
        const val = loaded[locale][shard].data[key];
        const meta = inspectTemplate(val);
        if (!meta.balanced) {
          problems.push(`Unbalanced braces in ${locale}/${shard}:${key}`);
          continue;
        }
        if (meta.weirdExprs.length > 0) {
          problems.push(
            `Unsupported brace expression in ${locale}/${shard}:${key}: ${JSON.stringify(meta.weirdExprs)}`
          );
        }
        const locVarsSig = [...meta.vars].sort().join(",");
        if (locVarsSig !== baseVarsSig) {
          problems.push(
            `Variable mismatch in ${locale}/${shard}:${key}: expected [${baseVarsSig}], got [${locVarsSig}]`
          );
        }
        for (const plural of meta.plurals) {
          if (plural.malformed) {
            problems.push(`Malformed plural block in ${locale}/${shard}:${key}`);
          }
          if (!plural.categories.includes("other")) {
            problems.push(`Plural block missing "other" branch in ${locale}/${shard}:${key}`);
          }
          for (const cat of plural.categories) {
            if (!VALID_PLURAL_CATEGORIES.has(cat)) {
              problems.push(
                `Invalid Intl.PluralRules category "${cat}" in ${locale}/${shard}:${key}`
              );
            }
          }
        }

        // Exercise actual runtime formatter & Intl.PluralRules for count = 0, 1, 2, 5
        for (const n of counts) {
          const params = {};
          for (const varName of meta.vars) {
            params[varName] = n;
          }
          const rendered = translators[locale](key, params);
          assert.ok(
            typeof rendered === "string" && rendered.trim().length > 0,
            `Empty rendered output for ${locale}/${shard}:${key} with n=${n}`
          );
          if (rendered.includes("{") || rendered.includes("}")) {
            problems.push(
              `Unexpanded placeholder after formatMessage in ${locale}/${shard}:${key} (n=${n}): ${rendered}`
            );
          }
          if (meta.plurals.length > 0 && rendered.includes("#") && !val.replace(/\{[\s\S]*\}/g, "").includes("#")) {
            problems.push(
              `Unreplaced "#" plural token in ${locale}/${shard}:${key} (n=${n}): ${rendered}`
            );
          }
        }

        // Verify English plural blocks genuinely include a singular `one` form
        if (locale === "en" && meta.plurals.length > 0) {
          for (const plural of meta.plurals) {
            if (!plural.categories.includes("one")) {
              problems.push(`English plural block missing "one" branch in en/${shard}:${key}`);
            }
          }
        }
      }
    }
  }

  assert.deepEqual(problems, []);
});

test("Script purity: 0 CJK in en, 0 Han/Kana in ko, 0 Simplified-only leaks in zh-TW and ja", () => {
  const loaded = loadAllLocaleShards();
  const problems = [];

  const anyCjkRe = /[\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]/;
  const fullWidthPunctRe = /[，。！？；：（）【】「」『』《》、]/;
  const hanOrKanaRe = /[\u4e00-\u9fff\u3040-\u30ff]/;
  const hangulRe = /[\uac00-\ud7af]/;
  const kanaOrHangulRe = /[\u3040-\u30ff\uac00-\ud7af]/;

  for (const shard of SHARDS) {
    for (const [key, value] of Object.entries(loaded.en[shard].data)) {
      if (anyCjkRe.test(value)) {
        problems.push(`CJK character leaked into en/${shard}:${key} => ${JSON.stringify(value)}`);
      }
      if (fullWidthPunctRe.test(value)) {
        problems.push(`Full-width CJK punctuation leaked into en/${shard}:${key} => ${JSON.stringify(value)}`);
      }
    }

    for (const [key, value] of Object.entries(loaded.ko[shard].data)) {
      if (hanOrKanaRe.test(value)) {
        problems.push(`Han/Kana character leaked into ko/${shard}:${key} => ${JSON.stringify(value)}`);
      }
    }

    for (const [key, value] of Object.entries(loaded["zh-TW"][shard].data)) {
      if (kanaOrHangulRe.test(value)) {
        problems.push(`Kana/Hangul leaked into zh-TW/${shard}:${key} => ${JSON.stringify(value)}`);
      }
      const leaked = [...value].filter((ch) => SC_ONLY_FOR_ZHTW.has(ch));
      if (leaked.length > 0) {
        problems.push(
          `Simplified-only char [${[...new Set(leaked)].join("")}] leaked into zh-TW/${shard}:${key} => ${JSON.stringify(value)}`
        );
      }
    }

    for (const [key, value] of Object.entries(loaded.ja[shard].data)) {
      if (hangulRe.test(value)) {
        problems.push(`Hangul leaked into ja/${shard}:${key} => ${JSON.stringify(value)}`);
      }
      const leaked = [...value].filter((ch) => SC_ONLY_FOR_JA.has(ch));
      if (leaked.length > 0) {
        problems.push(
          `Simplified-only char [${[...new Set(leaked)].join("")}] leaked into ja/${shard}:${key} => ${JSON.stringify(value)}`
        );
      }
    }
  }

  assert.deepEqual(problems, []);
});

test("resolveSystemLocale matrix maps all required variants deterministically and falls back to en", () => {
  const cases = [
    [["zh-CN"], "zh-CN"],
    [["zh-Hans"], "zh-CN"],
    [["zh-Hans-CN"], "zh-CN"],
    [["zh-SG"], "zh-CN"],
    [["zh"], "zh-CN"],
    [["zh_CN.UTF-8"], "zh-CN"],
    [["zh-TW"], "zh-TW"],
    [["zh-HK"], "zh-TW"],
    [["zh-MO"], "zh-TW"],
    [["zh-Hant"], "zh-TW"],
    [["zh-Hant-HK"], "zh-TW"],
    [["zh_TW.UTF-8@posix"], "zh-TW"],
    [["ja-JP"], "ja"],
    [["ja"], "ja"],
    [["ko-KR"], "ko"],
    [["ko"], "ko"],
    [["en-US"], "en"],
    [["en-GB"], "en"],
    [["fr-FR"], "en"],
    [["de-DE"], "en"],
    [["es"], "en"],
    [["fr-FR", "de-DE", "es"], "en"],
    [["fr-FR", "ko-KR"], "ko"],
    [["C", "POSIX"], "en"],
    [[], "en"],
  ];

  for (const [tags, expected] of cases) {
    assert.equal(
      i18n.resolveSystemLocale(tags),
      expected,
      `resolveSystemLocale(${JSON.stringify(tags)}) expected ${expected}`
    );
  }
});

test("Source code coverage scan: 0 unextracted hardcoded CJK UI literals remain in apps/desktop/ui/src/**/*.{ts,tsx}", () => {
  const cjkRe = /[\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]/;

  const excludedFiles = new Set(["lib/previewAdapter.ts", "lib/bindings.ts"]);
  const excludedPrefixes = ["lib/previewAdapter/"];

  // Tightly-scoped non-UI protocol, parser, autonym, and backend error-matching allowlist.
  const lineAllowlist = new Map([
    [
      "i18n/core.ts",
      [
        /autonym:\s*"(?:简体中文|繁體中文|日本語|한국어)"/,
        /"尚未生成关注点，请先选择本地个人文档目录、上传写作内容或抓取社媒收藏，待关注点生成后再开始抓取"/,
        /"正在生成关注点，请等待关注点生成就绪后再开始抓取"/,
        /"存储目录正在切换中，请等待切换完成后再开始采集"/,
        /^\s*同步完成:\s*"shell\.stage\.syncCompleted",/,
      ],
    ],
    [
      "components/MarkdownView.tsx",
      [
        /heading\.includes\("(?:客观事实|外部观点|个人立场|方法论推论|AI 推论|观点演化记录)"\)/,
      ],
    ],
    [
      "lib/desktopShell.ts",
      [/\^?\(\\d\{4\}\)\(\?:-\/年\)|\(\?:-\/月\)|日\?\$/],
    ],
    [
      "components/SyncStatusPill.tsx",
      [/^\s*同步完成:\s*"chrome\.syncPill\.stage\.syncCompleted",/],
    ],
    [
      "views/settings/settingsState.ts",
      [/^\s*同步完成:\s*t\("settingsSub\.collection\.logStage\.syncDone"\),/],
    ],
    [
      "views/settings/CollectionScheduleSubview.tsx",
      [/const BACKEND_SYNC_DONE_STAGE = "同步完成";/],
    ],
    [
      "App.tsx",
      [
        /ev\.stage === "同步完成"/,
        /ev\.detail\.includes\("(?:失败|降级|未连接|上限|跳过|不存在)"\)/,
      ],
    ],
    [
      "widget/RssWidgetApp.tsx",
      [/ev\.stage === "同步完成"/],
    ],
  ]);

  const sourceFiles = walkFiles(UI_SRC_DIR, (fullPath, name) => {
    if (!/\.(ts|tsx)$/.test(name)) return false;
    const rel = path.relative(UI_SRC_DIR, fullPath).replace(/\\/g, "/");
    if (rel.startsWith("locales/") || rel.includes("/__tests__/")) return false;
    if (excludedFiles.has(rel)) return false;
    if (excludedPrefixes.some((prefix) => rel.startsWith(prefix))) return false;
    return true;
  }).sort();

  const leaks = [];
  for (const fullPath of sourceFiles) {
    const rel = path.relative(UI_SRC_DIR, fullPath).replace(/\\/g, "/");
    const raw = fs.readFileSync(fullPath, "utf8");
    const stripped = stripTsComments(raw);
    const strippedLines = stripped.split("\n");
    const origLines = raw.split("\n");
    const allowedPatterns = lineAllowlist.get(rel) ?? [];

    for (let idx = 0; idx < strippedLines.length; idx += 1) {
      const line = strippedLines[idx];
      if (!cjkRe.test(line)) continue;
      if (allowedPatterns.some((pattern) => pattern.test(line))) continue;
      leaks.push(`${rel}:${idx + 1}: ${origLines[idx].trim()}`);
    }
  }

  assert.deepEqual(leaks, [], `Found unextracted CJK UI literals:\n${leaks.join("\n")}`);
});

test("All 12 docs/profile/*/profile.json files contain all 5 locale keys in display_names", () => {
  const entries = fs
    .readdirSync(PROFILES_DIR, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => path.join(PROFILES_DIR, entry.name, "profile.json"))
    .filter((filePath) => fs.existsSync(filePath))
    .sort();

  assert.equal(entries.length, 12, `Expected 12 content profiles under ${PROFILES_DIR}`);

  const anyCjkRe = /[\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]/;
  const hanOrKanaRe = /[\u4e00-\u9fff\u3040-\u30ff]/;
  const problems = [];

  for (const filePath of entries) {
    const profileId = path.basename(path.dirname(filePath));
    const parsed = JSON.parse(fs.readFileSync(filePath, "utf8"));
    const displayNames = parsed.display_names;
    if (!displayNames || typeof displayNames !== "object") {
      problems.push(`${profileId}: missing display_names object`);
      continue;
    }
    for (const locale of LOCALES) {
      const val = displayNames[locale];
      if (typeof val !== "string" || val.trim().length === 0) {
        problems.push(`${profileId}: missing or empty display_names["${locale}"]`);
      }
    }
    if (typeof displayNames.en === "string" && anyCjkRe.test(displayNames.en)) {
      problems.push(`${profileId}: CJK leaked into display_names.en (${displayNames.en})`);
    }
    if (typeof displayNames.ko === "string" && hanOrKanaRe.test(displayNames.ko)) {
      problems.push(`${profileId}: Han/Kana leaked into display_names.ko (${displayNames.ko})`);
    }
    if (typeof displayNames["zh-TW"] === "string") {
      const leaked = [...displayNames["zh-TW"]].filter((ch) => SC_ONLY_FOR_ZHTW.has(ch));
      if (leaked.length > 0) {
        problems.push(`${profileId}: SC-only char [${leaked.join("")}] in display_names["zh-TW"]`);
      }
    }
    if (typeof displayNames.ja === "string") {
      const leaked = [...displayNames.ja].filter((ch) => SC_ONLY_FOR_JA.has(ch));
      if (leaked.length > 0) {
        problems.push(`${profileId}: SC-only char [${leaked.join("")}] in display_names.ja`);
      }
    }
  }

  assert.deepEqual(problems, []);
});

test("Rust src-tauri tr()/tr_args() shell keys exist in all 5 locales and match Rust placeholder capabilities", () => {
  const loaded = loadAllLocaleShards();
  const i18nRsPath = path.join(TAURI_SRC_DIR, "i18n.rs");
  const i18nRsSrc = fs.readFileSync(i18nRsPath, "utf8");
  const rustSupportsPlural = /\bplural\b/.test(i18nRsSrc.split("#[cfg(test)]")[0]);

  const rsFiles = walkFiles(TAURI_SRC_DIR, (_fp, name) => name.endsWith(".rs")).sort();
  const problems = [];

  for (const fullPath of rsFiles) {
    const rel = path.relative(REPO_ROOT, fullPath).replace(/\\/g, "/");
    // Scan production code above `#[cfg(test)]`
    const prodSrc = fs.readFileSync(fullPath, "utf8").split("#[cfg(test)]")[0];

    const trCallRe = /\btr(?:_args)?\s*\(\s*[^,"]+,\s*"([^"]+)"/g;
    let match;
    while ((match = trCallRe.exec(prodSrc)) !== null) {
      const key = match[1];
      const isArgsCall = match[0].startsWith("tr_args");
      for (const locale of LOCALES) {
        const val = loaded[locale].shell.data[key];
        if (typeof val !== "string" || val.trim().length === 0) {
          problems.push(`Rust ${rel} references missing shell.json key "${key}" in ${locale}`);
          continue;
        }
        if (isArgsCall && !rustSupportsPlural && /,\s*plural\s*,/.test(val)) {
          problems.push(
            `Rust tr_args() in ${rel} calls "${key}", whose ${locale}/shell.json value uses ICU plural syntax unsupported by src-tauri/src/i18n.rs::tr_args: ${JSON.stringify(val)}`
          );
        }
      }
    }
  }

  assert.deepEqual(problems, []);
});
