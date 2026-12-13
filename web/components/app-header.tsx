"use client";

import Link from "next/link";
import { usePathname } from "next/navigation";
import { cn } from "@/lib/utils";
import { UpdateButton } from "@/components/update-button";
import { UserMenu } from "@/components/user-menu";

const NAV = [
  { href: "/", label: "域名" },
  { href: "/origins/", label: "回源" },
  { href: "/credentials/", label: "凭据" },
  { href: "/data/", label: "数据" },
  { href: "/guide/", label: "教程" },
];

// AppHeader 是全站唯一导航。当前项按路径前缀高亮, 首页只在完全匹配时高亮,
// 否则详情页会把三个入口全点亮。
//
// 它同时是桌面窗口的标题栏: 空白处可拖动、双击最大化, 链接和按钮不参与拖动;
// 左右按 --titlebar-start / --titlebar-end 让出系统或自绘的窗口按钮。
export function AppHeader() {
  const pathname = usePathname();

  return (
    <header
      data-tauri-drag-region="deep"
      className="border-border/60 bg-background z-20 h-(--titlebar-height) shrink-0 border-b"
    >
      <div className="flex h-full items-center gap-5 pr-[calc(var(--titlebar-end)+0.5rem)] pl-[calc(var(--titlebar-start)+1rem)]">
        <Link href="/" className="text-base leading-none font-semibold tracking-tight">
          splitdns
        </Link>
        <nav className="flex shrink-0 items-center gap-1 text-sm">
          {NAV.map((item) => {
            const active =
              item.href === "/" ? pathname === "/" : pathname.startsWith(item.href);
            return (
              <Link
                key={item.href}
                href={item.href}
                className={cn(
                  "rounded-md px-3 py-1.5 transition-colors",
                  active
                    ? "bg-accent text-accent-foreground font-medium"
                    : "text-muted-foreground hover:text-foreground hover:bg-accent/50",
                )}
              >
                {item.label}
              </Link>
            );
          })}
        </nav>
        <div className="ml-auto flex min-w-0 items-center gap-2">
          <UpdateButton />
          <UserMenu />
        </div>
      </div>
    </header>
  );
}
