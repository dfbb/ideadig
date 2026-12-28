import { X } from "lucide-react";
import { formatShortcut } from "../lib/desktopShell";
import { Modal } from "./Modal";

interface ShortcutHelpModalProps {
  open: boolean;
  onClose: () => void;
}

interface ShortcutRow {
  keys: string[];
  label: string;
  range?: boolean;
}

const GROUPS: Array<{ title: string; items: ShortcutRow[] }> = [
  {
    title: "全局导航",
    items: [
      { keys: ["Mod+K"], label: "打开全局命令与快速检索" },
      { keys: ["Mod+1", "Mod+5"], label: "切换 5 大内容工作区", range: true },
      { keys: ["Mod+,"], label: "打开采集与设置" },
      { keys: ["Mod+\\"], label: "展开 / 收起左侧导航栏" },
      { keys: ["Mod+["], label: "返回上一个工作区" },
      { keys: ["Mod+]"], label: "前进到下一个工作区" },
      { keys: ["Mod+F"], label: "聚焦当前页搜索框" },
      { keys: ["?"], label: "显示 / 关闭快捷键一览" },
    ],
  },
  {
    title: "今日阅读流（高速精读）",
    items: [
      { keys: ["J", "↓"], label: "下一篇文章" },
      { keys: ["K", "↑"], label: "上一篇文章" },
      { keys: ["N"], label: "跳到下一篇未读文章" },
      { keys: ["U"], label: "切换「仅看未读」筛选" },
      { keys: ["Z"], label: "切换专注精读模式（隐藏列表）" },
      { keys: ["1", "2", "3", "4"], label: "赞同 / 质量差 / 少看此类 / 有异议" },
      { keys: ["S"], label: "收藏 / 取消收藏" },
      { keys: ["M"], label: "切换已读 / 未读状态" },
      { keys: ["C"], label: "复制文章链接" },
      { keys: ["T"], label: "切换中文译文与原文（或立即翻译）" },
      { keys: ["O"], label: "在浏览器中阅读原文" },
      { keys: ["A"], label: "发送至知识对话深入追问" },
      { keys: ["W"], label: "以本文直接转入创作台" },
      { keys: ["I"], label: "查看本文推荐筛选全链路日志" },
    ],
  },
  {
    title: "知识库与对话",
    items: [
      { keys: ["↑", "↓"], label: "在知识页目录中上下切换" },
      { keys: ["Mod+N"], label: "在知识对话/创作台快速新建" },
      { keys: ["/"], label: "在对话输入框唤起分析技能" },
      { keys: ["@"], label: "在对话输入框引用知识页或个人文档" },
      { keys: ["Enter"], label: "发送消息（Shift+Enter 换行）" },
      { keys: ["Esc"], label: "中断流式生成 / 关闭弹层" },
    ],
  },
  {
    title: "创作台与认知配置",
    items: [
      { keys: ["Mod+S"], label: "保存当前草稿 / 兴趣与方法论更改" },
      { keys: ["Enter"], label: "提交行内关键词 / PPT 微调指令" },
      { keys: ["Mod+Enter"], label: "提交个人立场编辑 / 上传新写作" },
      { keys: ["Esc"], label: "取消当前行内编辑" },
    ],
  },
];

function formatKeyToken(token: string): string {
  if (token.includes("Mod+")) return formatShortcut(token);
  return token;
}

export function ShortcutHelpModal({ open, onClose }: ShortcutHelpModalProps) {
  if (!open) return null;
  return (
    <Modal labelledBy="shortcut-help-title" onDismiss={onClose} dismissOnBackdrop>
      <div
        tabIndex={-1}
        autoFocus
        className="w-full max-w-[700px] overflow-hidden rounded-[8px] border shadow-xl outline-none"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border-strong)",
        }}
      >
        <div
          className="flex items-center justify-between border-b px-4 py-2.5"
          style={{ borderColor: "var(--border)" }}
        >
          <div>
            <h2 id="shortcut-help-title" className="text-[14px] font-semibold">
              键盘快捷键一览
            </h2>
            <p className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
              全键盘高效操作，在输入框内打字时单键快捷键自动停用
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="btn-base btn-ghost btn-sm"
            aria-label="关闭快捷键一览"
          >
            <X size={14} />
          </button>
        </div>

        <div className="scroll-region grid max-h-[540px] grid-cols-1 items-start gap-3.5 p-4 sm:grid-cols-2">
          {GROUPS.map((group) => (
            <section
              key={group.title}
              className="rounded-[6px] border p-3"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-canvas)",
              }}
            >
              <h3
                className="mb-2 text-[12px] font-semibold"
                style={{ color: "var(--ink)" }}
              >
                {group.title}
              </h3>
              <ul className="m-0 list-none space-y-1.5 p-0 text-[12px]">
                {group.items.map((item) => (
                  <li
                    key={item.label}
                    className="flex items-center justify-between gap-2"
                  >
                    <span className="min-w-0" style={{ color: "var(--ink-secondary)" }}>
                      {item.label}
                    </span>
                    <span className="flex shrink-0 items-center gap-1">
                      {item.keys.map((k, idx) => (
                        <span key={k} className="inline-flex items-center gap-1">
                          {idx > 0 && (
                            <span className="text-[10px]" style={{ color: "var(--ink-muted)" }}>
                              {item.range ? "–" : "/"}
                            </span>
                          )}
                          <kbd className="kbd-hint">{formatKeyToken(k)}</kbd>
                        </span>
                      ))}
                    </span>
                  </li>
                ))}
              </ul>
            </section>
          ))}
        </div>
      </div>
    </Modal>
  );
}
