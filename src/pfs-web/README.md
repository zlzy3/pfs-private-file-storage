# PFS 管理控制台前端

纯静态前端（无构建依赖），按 `PFS-UI-001 v1.0.1` 设计规范实现，配合 `src/pfs-backend` 使用。

## 文件

| 文件 | 说明 |
|---|---|
| `index.html` | 登录页与控制台结构入口 |
| `tokens.css` | 设计令牌（深松绿 / 暖纸底色 / 4pt 间距 / 状态色） |
| `components.css` | 组件样式（按钮、表单、卡片、抽屉、弹窗、表格、状态） |
| `app.css` | 页面级补充样式，全部引用 `tokens.css` 变量 |
| `app.js` | 登录鉴权、文件管理、用户与配额管理、审计日志、系统统计 |

## 部署

将 5 个静态文件复制到 Nginx 站点根目录（如 `/var/www/pfs`），由 Nginx 托管静态资源并反代 `/api/v1/`：

```nginx
server {
    listen 80;
    root /var/www/pfs;
    index index.html;

    add_header X-Content-Type-Options "nosniff" always;
    add_header Cache-Control "no-store" always;
    add_header X-Frame-Options "DENY" always;
    add_header Referrer-Policy "no-referrer" always;
    add_header Content-Security-Policy "default-src 'self'; object-src 'none'; frame-ancestors 'none'" always;

    location = /api/v1/auth/login { limit_req zone=pfs_login burst=3 nodelay; limit_req_status 429; proxy_pass http://127.0.0.1:8080; }
    location = /api/v1/auth/register { return 403; }
    location ^~ /api/v1/ { proxy_pass http://127.0.0.1:8080; }
    location / { try_files $uri $uri/ /index.html; }
}
```

生产示例见部署机 `/etc/nginx/conf.d/pfs.conf`。后端监听 `127.0.0.1:8080`，由 systemd 服务 `pfs` 管理。

## 说明

- 静态资源通过 `?v=16` 做缓存刷新；发布新版本时同步递增 `index.html` 中的版本号。
- 配额输入与展示统一使用二进制单位 `MiB` / `GiB`（1024 进制），创建用户与编辑用户共用同一套单位选择器。
- 用户管理表展示 `uid` 与服务器目录 `/srv/pfs/data/users/<uid>`（来自 `/admin/users` 的 `uid` 字段），支持按 UID 搜索、排序与一键复制路径。
- 上传弹窗支持「上传文件」与「上传文件夹」两种模式、拖拽选择、多文件与目录结构保留、逐项进度与失败重试；文件夹上传先逐级创建目录再逐文件上传，覆盖同名文件时按差额预检配额。
- 所有请求使用 `cache: 'no-store'`，避免浏览器缓存导致越权或统计不刷新。
- 会话令牌保存在 `localStorage`，JWT 有效期 30 分钟；退出时调用 `/api/v1/auth/logout` 并清空本地存储、DOM 与定时器，同时通过 `storage` 事件同步其他标签页。
- 因 CSP 限制，页面不使用 inline style / inline script。
- 统计口径：存储池空间来自后端 `/admin/stats` 的 `pool_bytes`；实际可用空间为 `disk_free_bytes`；可分配空间为 `pool_bytes - allocated_quota_bytes`，服务端硬限制分配总配额不得超过存储池。
