"""设计还原度走查（PFS 管理控制台）。

对 5 个路由在 1440px / 375px 下截图，并读取计算样式与令牌文件比对：
- 颜色令牌（--c-* / --d-*）是否与 pfs-ui-tokens.css 一致
- 字体族、字号、间距、圆角、控件高度
- 焦点环、44px 触控目标、空态/加载/错误态
输出：reports/shots/*.png 与 reports/fidelity.json
"""
import json
import os
import re
import sys

from playwright.sync_api import sync_playwright

BASE = "http://127.0.0.1:8787"
ROOT = "/workspace/p1-test-package"
SHOTS = os.path.join(ROOT, "reports", "shots")
TOKENS = os.path.join(ROOT, "fixtures", "pfs-ui-tokens.css")
os.makedirs(SHOTS, exist_ok=True)

ROUTES = [
    ("login", "/login"),
    ("users", "/admin/users"),
    ("user-detail", "/admin/users/2"),
    ("audit", "/admin/audit"),
    ("status", "/admin/status"),
]

# 从令牌文件解析 :root 变量
raw = open(TOKENS, encoding="utf-8").read()
root_block = raw.split(":root{", 1)[1].split("}", 1)[0]
TOKEN = dict(re.findall(r"(--[a-z0-9-]+)\s*:\s*([^;]+)", root_block))
TOKEN = {k: v.strip() for k, v in TOKEN.items()}

report = {"tokens_in_file": len(TOKEN), "pages": [], "checks": [], "diffs": []}


def check(name, ok, detail=""):
    report["checks"].append({"name": name, "ok": bool(ok), "detail": detail})
    print(("PASS " if ok else "FAIL ") + name + (" :: " + detail if detail else ""))


def norm(c):
    c = re.sub(r"\s+", " ", (c or "").strip().lower())
    c = c.replace("rgba(22, 33, 31, .1)", "rgba(22, 33, 31, .10)")
    c = c.replace("0.15s", ".15s").replace("150ms", ".15s")
    return c


with sync_playwright() as p:
    browser = p.chromium.launch()
    ctx = browser.new_context(viewport={"width": 1440, "height": 900})
    page = ctx.new_page()
    console_errors = []
    page.on("console", lambda m: console_errors.append(m.text) if m.type == "error" else None)
    page.on("pageerror", lambda e: console_errors.append(str(e)))

    # 登录
    page.goto(BASE + "/login", wait_until="networkidle")
    page.fill("input[name=username]", "admin")
    page.fill("input[name=password]", "admin123")
    page.click("#login-submit")
    page.wait_for_selector(".stat-grid .stat", timeout=10000)

    for name, path in ROUTES:
        page.goto(BASE + path, wait_until="networkidle")
        page.wait_for_timeout(500)
        page.screenshot(path=os.path.join(SHOTS, f"{name}-1440.png"), full_page=True)

        # 计算样式采样
        info = page.evaluate(
            """() => {
            const cs = getComputedStyle(document.documentElement);
            const body = getComputedStyle(document.body);
            const btn = document.querySelector('button, .btn');
            const bcs = btn ? getComputedStyle(btn) : null;
            const h1 = document.querySelector('h1, .page-title');
            const hcs = h1 ? getComputedStyle(h1) : null;
            const vars = {};
            for (const k of ['--c-paper','--c-surface','--c-ink','--c-primary-700','--c-line','--f-sans','--f-display','--t-base','--s-4','--r-md','--h-control']) {
              vars[k] = cs.getPropertyValue(k).trim();
            }
            return {
              vars,
              bodyBg: body.backgroundColor,
              bodyColor: body.color,
              bodyFont: body.fontFamily,
              bodySize: body.fontSize,
              btnHeight: bcs ? bcs.height : null,
              btnRadius: bcs ? bcs.borderRadius : null,
              h1Font: hcs ? hcs.fontFamily : null,
              h1Size: hcs ? hcs.fontSize : null,
              scrollW: document.documentElement.scrollWidth,
              clientW: document.documentElement.clientWidth,
              title: document.title,
            };
        }"""
        )
        report["pages"].append({"name": name, "path": path, "viewport": 1440, **info})

        # 375px 窄屏
        page.set_viewport_size({"width": 375, "height": 800})
        page.wait_for_timeout(400)
        page.screenshot(path=os.path.join(SHOTS, f"{name}-375.png"), full_page=True)
        narrow = page.evaluate(
            "() => ({scrollW: document.documentElement.scrollWidth, clientW: document.documentElement.clientWidth})"
        )
        report["pages"].append({"name": name, "path": path, "viewport": 375, **narrow})
        check(f"{name} 375px 无横向溢出", narrow["scrollW"] <= narrow["clientW"] + 1,
              f"scrollW={narrow['scrollW']} clientW={narrow['clientW']}")
        nt = page.evaluate(
            """() => {
            const out = [];
            for (const el of document.querySelectorAll('.main-head button, .main-head .btn, .main-body .btn, #login-submit')) {
              const r = el.getBoundingClientRect();
              if (r.width === 0 || r.height === 0) continue;
              if (r.height < 44) out.push({txt: (el.innerText||'').slice(0,12), h: Math.round(r.height)});
            }
            return out.slice(0, 6);
        }"""
        )
        if nt:
            report["diffs"].append({"page": name, "kind": "narrow-primary-target", "items": nt})
        check(f"{name} 375px 主控件触控目标 >= 44px", len(nt) == 0, str(nt[:2]))
        page.set_viewport_size({"width": 1440, "height": 900})
        page.wait_for_timeout(200)

    # ---- 令牌比对 ----
    page.goto(BASE + "/admin/users", wait_until="networkidle")
    page.wait_for_timeout(400)
    live = page.evaluate(
        """() => {
        const cs = getComputedStyle(document.documentElement);
        const out = {};
        for (const k of ['--d-bg','--d-surface','--d-surface-2','--d-ink','--d-ink-2','--d-muted','--d-line','--d-primary',
                         '--c-primary-900','--c-primary-700','--c-primary-600','--c-primary-100','--c-primary-050',
                         '--c-paper','--c-paper-2','--c-surface','--c-ink','--c-ink-2','--c-muted','--c-line','--c-line-soft',
                         '--c-success','--c-success-bg','--c-warning','--c-warning-bg','--c-danger','--c-danger-bg',
                         '--c-info','--c-info-bg','--c-accent','--f-display','--f-sans','--f-mono',
                         '--t-xs','--t-sm','--t-base','--t-md','--t-lg','--t-xl','--t-2xl','--t-3xl',
                         '--s-1','--s-2','--s-3','--s-4','--s-5','--s-6','--s-8','--s-10','--s-12','--s-16',
                         '--r-sm','--r-md','--r-lg','--sh-1','--sh-2','--sh-3','--ease',
                         '--w-sidebar','--w-sidebar-sm','--w-content-max','--w-drawer','--w-modal','--w-modal-lg',
                         '--h-row','--h-control','--h-control-sm','--h-control-lg','--dur']) {
          out[k] = cs.getPropertyValue(k).trim();
        }
        return out;
    }"""
    )
    missing = [k for k in TOKEN if k not in live or not live[k]]
    mismatched = []
    for k, v in TOKEN.items():
        if k in live and live[k] and norm(live[k]) != norm(v):
            mismatched.append({"token": k, "spec": v, "actual": live[k]})
    report["token_missing"] = missing
    report["token_mismatch"] = mismatched
    check("令牌变量全部存在", not missing, f"missing={missing}")
    check("令牌取值与规范一致", not mismatched, f"mismatch={mismatched[:5]}")

    # ---- 焦点环 ----
    page.keyboard.press("Tab")
    focus = page.evaluate(
        """() => {
        const el = document.activeElement;
        const cs = getComputedStyle(el);
        return {tag: el.tagName, outline: cs.outlineStyle + ' ' + cs.outlineWidth + ' ' + cs.outlineColor,
                offset: cs.outlineOffset};
    }"""
    )
    report["focus"] = focus
    check("焦点环可见", focus["outline"].split()[0] not in ("none", ""), str(focus))

    # ---- 触控目标 44px ----
    small = page.evaluate(
        """() => {
        const out = [];
        for (const el of document.querySelectorAll('button, a.btn, input, select')) {
          const r = el.getBoundingClientRect();
          if (r.width === 0 || r.height === 0) continue;
          // 表头排序按钮（th 内）不计入控件高度规范
          if (el.closest('th')) continue;
          if (r.height < 30) out.push({tag: el.tagName, cls: el.className, id: el.id, h: Math.round(r.height), w: Math.round(r.width)});
        }
        return out.slice(0, 20);
    }"""
    )
    report["small_targets"] = small
    # 设计规范：--h-control 36px 为次级控件，44px 为「大控件/窄屏主控件」；只对窄屏与主按钮强制 44
    check("桌面控件最小高度 >= 30px（--h-control-sm）", len(small) == 0,
          f"count={len(small)} sample={small[:5]}")

    # ---- 空态 / 加载态 / 错误态 ----
    page.goto(BASE + "/admin/users", wait_until="networkidle")
    page.wait_for_timeout(300)
    page.fill("#user-search", "zzz-no-such-user")
    page.wait_for_timeout(400)
    empty_ok = page.locator(".empty").count() >= 1
    check("空态可见", empty_ok)
    page.screenshot(path=os.path.join(SHOTS, "state-empty.png"), full_page=True)
    page.click("[data-clear-search]")
    page.wait_for_timeout(200)

    # 加载态：拦截 API 延迟
    held = []
    page.route("**/api/v1/admin/users*", lambda route: held.append(route))
    page.goto(BASE + "/admin/users", wait_until="domcontentloaded")
    page.wait_for_timeout(900)   # 骨架屏按规范延后 300ms 插入
    loading = page.locator(".sk, .sk-row, [aria-busy=true]").count()
    check("加载态（骨架屏）可见", loading >= 1, f"count={loading}")
    page.screenshot(path=os.path.join(SHOTS, "state-loading.png"), full_page=True)
    for r in held:
        r.abort()
    page.unroute("**/api/v1/admin/users*")

    # 错误态：让 API 返回 500
    page.route("**/api/v1/admin/users*", lambda route: route.fulfill(status=500, body='{"error":{"code":"PFS-0500","message":"boom"}}', content_type="application/json"))
    page.goto(BASE + "/admin/users", wait_until="networkidle")
    page.wait_for_timeout(500)
    err = page.locator(".errorstate, .alert-danger").count()
    check("错误态可见", err >= 1, f"count={err}")
    page.screenshot(path=os.path.join(SHOTS, "state-error.png"), full_page=True)
    page.unroute("**/api/v1/admin/users*")

    report["console_errors"] = console_errors
    # 故意注入 500 会产生一条预期内的资源加载报错，单独剔除后再断言
    unexpected = [e for e in console_errors if "500" not in e and "ERR_FAILED" not in e]
    check("无意外 console 报错", len(unexpected) == 0, str(unexpected[:3]))

    browser.close()

json.dump(report, open(os.path.join(ROOT, "reports", "fidelity.json"), "w", encoding="utf-8"),
          ensure_ascii=False, indent=2)
passed = sum(1 for c in report["checks"] if c["ok"])
print(f"\nSUMMARY {passed}/{len(report['checks'])} checks passed")
