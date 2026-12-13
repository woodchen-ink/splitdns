"use client";

import { getCurrentWindow } from "@tauri-apps/api/window";
import { Copy, Minus, Square, X } from "lucide-react";
import { useEffect, useState } from "react";
import { titlebarStyle } from "@/lib/app-shell";
import { cn } from "@/lib/utils";

// WindowControls 是 Windows 上自绘的窗口按钮 (系统标题栏已去掉, 见 src-tauri/src/main.rs)。
// macOS 用系统的红黄绿按钮, 浏览器里没有窗口可控, 两种情况都不渲染。
//
// 在根布局挂一次, 压在所有页面右上角: 登录页与读取中的页面同样要能关掉窗口。
// 按钮不带底色, 透出所在那一行; 顶栏靠 --titlebar-end 让出这段宽度。
export function WindowControls() {
  const [visible, setVisible] = useState(false);
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (titlebarStyle() !== "windows") {
      return;
    }
    const sync = () => void getCurrentWindow().isMaximized().then(setMaximized, () => {});
    const frame = requestAnimationFrame(() => {
      setVisible(true);
      sync();
    });
    window.addEventListener("resize", sync);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("resize", sync);
    };
  }, []);

  if (!visible) {
    return null;
  }

  const win = getCurrentWindow();
  const buttons = [
    { label: "最小化", icon: Minus, run: () => win.minimize() },
    {
      label: maximized ? "还原" : "最大化",
      icon: maximized ? Copy : Square,
      run: () => win.toggleMaximize(),
    },
    { label: "关闭", icon: X, run: () => win.close() },
  ];

  return (
    <div className="fixed top-0 right-0 z-60 flex h-(--titlebar-height)">
      {buttons.map(({ label, icon: Icon, run }) => (
        <button
          key={label}
          type="button"
          // 与系统窗口按钮一致, 不进 Tab 顺序
          tabIndex={-1}
          aria-label={label}
          title={label}
          onClick={() => void run().catch(() => {})}
          className={cn(
            "text-foreground flex h-full w-10 items-center justify-center transition-colors",
            label === "关闭" ? "hover:bg-destructive hover:text-white" : "hover:bg-accent",
          )}
        >
          <Icon className={label === "最小化" || label === "关闭" ? "size-4" : "size-3.5"} />
        </button>
      ))}
    </div>
  );
}
