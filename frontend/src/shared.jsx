import { cloneElement, createContext, useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import {
  CheckCircle2, ChevronDown, ChevronLeft, ChevronRight, CircleAlert, Info, LogOut, Menu, Moon, Sun, X,
} from 'lucide-react';

const ToastContext = createContext(() => {});

export function useToast() {
  return useContext(ToastContext);
}

export function ToastProvider({ children }) {
  const [items, setItems] = useState([]);
  const timers = useRef(new Map());

  const dismiss = useCallback((id) => {
    const timer = timers.current.get(id);
    if (timer) {
      clearTimeout(timer);
      timers.current.delete(id);
    }
    setItems((prev) => prev.filter((item) => item.id !== id));
  }, []);

  const push = useCallback((message, tone = 'info') => {
    if (!message) return;
    const id = Date.now() + Math.random();
    setItems((prev) => [...prev.slice(-3), { id, message, tone }]);
    const timer = setTimeout(() => dismiss(id), 3400);
    timers.current.set(id, timer);
  }, [dismiss]);

  useEffect(() => () => {
    for (const timer of timers.current.values()) clearTimeout(timer);
    timers.current.clear();
  }, []);

  return <ToastContext.Provider value={push}>
    {children}
    {items.length > 0 && <div className="toast-viewport" role="region" aria-label="系统通知">
      {items.map((item) => {
        const Icon = item.tone === 'success' ? CheckCircle2 : item.tone === 'error' ? CircleAlert : Info;
        return <div key={item.id} className={`toast toast--${item.tone}`} role={item.tone === 'error' ? 'alert' : 'status'}>
          <Icon size={18} aria-hidden="true" />
          <span>{item.message}</span>
          <button type="button" className="toast-close" aria-label="关闭通知" onClick={() => dismiss(item.id)}>
            <X size={15} aria-hidden="true" />
          </button>
        </div>;
      })}
    </div>}
  </ToastContext.Provider>;
}

export async function api(path, { method = 'GET', body, signal } = {}) {
  const response = await fetch(path, {
    method, signal, cache: 'no-store',
    headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = response.status === 204 ? {} : await response.json().catch(() => ({}));
  if (!response.ok || data.success === false) {
    throw Object.assign(new Error(data.error || data.detail || '请求失败（HTTP ' + response.status + '）'), {
      status: response.status,
    });
  }
  return data;
}

export const portalApi = (path, options) => api('/api/portal' + path, options);

export function useResource(load, key) {
  const [result, setResult] = useState(null);
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (key == null) return;
    const controller = new AbortController();
    load(key, { signal: controller.signal }).then(
      (data) => {
        if (!controller.signal.aborted) setResult({ key, revision, data });
      },
      (error) => {
        if (!controller.signal.aborted) setResult({ key, revision, error: error.message });
      },
    );
    return () => controller.abort();
  }, [key, revision, load]);
  const current = result?.key === key ? result : null;
  const refresh = useCallback(() => setRevision((value) => value + 1), []);
  return {
    data: current?.data,
    error: current?.error,
    loading: key != null && current?.revision !== revision,
    refresh,
  };
}

export function useTheme() {
  const [theme, setTheme] = useState(() => {
    try {
      const saved = (localStorage.getItem('yingdu_theme') ?? localStorage.getItem('pley302_theme'));
      if (saved === 'light' || saved === 'dark') return saved;
    } catch {
      // Fall back to the default light theme if storage is unavailable.
    }
    return 'light';
  });
  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);
  function toggle() {
    const next = theme === 'dark' ? 'light' : 'dark';
    setTheme(next);
    try {
      localStorage.setItem('yingdu_theme', next);
    } catch {
      // The theme still applies for this page.
    }
  }
  return { theme, toggle };
}

export function Button({ children, icon: Icon, variant = 'default', className = '', type = 'button', ...props }) {
  return <button type={type} className={`button button--${variant} ${className}`} {...props}>
    {Icon && <Icon aria-hidden="true" size={17} />}
    {children}
  </button>;
}

export function Brand({ label, minimal = false }) {
  return <div className="brand">
    <svg className="brand-logo" viewBox="0 0 226 112" role="img" aria-label="映渡 Yingdu">
      <use href="/assets/logo.svg#symbol" />
      <use href="/assets/logo.svg#wordmark" />
    </svg>
    <svg className="brand-mark" viewBox="8 8 96 96" role="img" aria-label="映渡 Yingdu">
      <use href="/assets/logo.svg#symbol" />
    </svg>
    {!minimal && label && <small className="brand-label">{label}</small>}
  </div>;
}

export function ThemeButton({ theme, toggle }) {
  const label = theme === 'dark' ? '切换到浅色主题' : '切换到深色主题';
  return <Button icon={theme === 'dark' ? Sun : Moon} variant="ghost" className="icon-button"
    title={label} aria-label={label} onClick={toggle} />;
}

function AccountMenu({ profile, link, onLogout }) {
  const [open, setOpen] = useState(false);
  const root = useRef(null);
  const initial = [...profile.username][0]?.toUpperCase() || 'P';

  useEffect(() => {
    if (!open) return;
    function onPointerDown(event) {
      if (!root.current?.contains(event.target)) setOpen(false);
    }
    function onKeyDown(event) {
      if (event.key === 'Escape') setOpen(false);
    }
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  return <div className="popover-anchor" ref={root}>
    <button type="button" className="account-menu-trigger" aria-haspopup="menu" aria-expanded={open}
      aria-label={`账户菜单：${profile.username}`} onClick={() => setOpen((v) => !v)}>
      <span className="avatar" aria-hidden="true">{initial}</span>
      <span className="account-menu-name">{profile.username}</span>
      <ChevronDown size={14} className="account-menu-caret" aria-hidden="true" />
    </button>
    {open && <div className="topbar-popover account-popover" role="menu">
      <div className="account-popover-head">
        <span className="avatar avatar--lg" aria-hidden="true">{initial}</span>
        <div className="account-popover-info">
          <strong title={profile.username}>{profile.username}</strong>
          <small className="muted">{profile.server || '本地管理员'}</small>
        </div>
        <Badge tone="info">{profile.media ? '媒体管理' : '本地管理'}</Badge>
      </div>
      <div className="account-popover-actions">
        {link && <a className="popover-item" role="menuitem" href={link.href} onClick={() => setOpen(false)}>
          <link.icon size={15} aria-hidden="true" /><span>{link.label}</span>
          <ChevronRight size={14} className="nav-arrow" aria-hidden="true" />
        </a>}
        <button type="button" className="popover-item popover-item--danger" role="menuitem"
          onClick={() => { setOpen(false); onLogout(); }}>
          <LogOut size={15} aria-hidden="true" /><span>退出登录</span>
        </button>
      </div>
    </div>}
  </div>;
}

export function Shell({
  label, groups, page, onNavigate, profile, link, theme, onLogout, tools,
  version, versionTitle, online = true, layout = 'sidebar', children,
}) {
  const [menu, setMenu] = useState(false);
  const [collapsed, setCollapsed] = useState(() => {
    try {
      return (localStorage.getItem('yingdu_sidebar') ?? localStorage.getItem('pley302_sidebar')) === '1';
    } catch {
      return false;
    }
  });
  const main = useRef(null);
  const menuButton = useRef(null);
  const firstLink = useRef(null);
  const allItems = groups.flatMap((group) => group.items);
  const active = allItems.find((item) => item.id === page) ?? allItems[0];
  const initial = [...profile.username][0]?.toUpperCase() || 'P';
  const versionText = version ? (version.startsWith('v') ? version : 'v' + version) : '—';
  const shortVersion = version ? 'v' + version.split('.').slice(0, 2).join('.') : '—';

  useEffect(() => {
    if (menu) firstLink.current?.focus();
  }, [menu]);

  function toggleCollapsed() {
    const next = !collapsed;
    setCollapsed(next);
    try {
      localStorage.setItem('yingdu_sidebar', next ? '1' : '0');
    } catch {
      // Ignore storage errors.
    }
  }

  function select(next) {
    setMenu(false);
    if (next !== page) {
      onNavigate(next);
      window.scrollTo(0, 0);
    }
    main.current?.focus({ preventScroll: true });
  }

  const drawer = <aside className={`sidebar ${menu ? 'sidebar--open' : ''}`} id="workspace-navigation">
    <Brand label={label} />
    {layout === 'sidebar' && <button type="button" className="sidebar-collapse" aria-label={collapsed ? '展开侧边栏' : '折叠侧边栏'}
      title={collapsed ? '展开侧边栏' : '折叠侧边栏'} onClick={toggleCollapsed}>
      {collapsed ? <ChevronRight size={14} aria-hidden="true" /> : <ChevronLeft size={14} aria-hidden="true" />}
    </button>}
    <nav aria-label={label}>
      {groups.map((group, groupIndex) => <div className="nav-group" key={group.label ?? group.items[0].id}>
        {group.label && <p>{group.label}</p>}
        {group.items.map(({ id, label: text, icon: Icon }, index) => <button
          ref={groupIndex === 0 && index === 0 ? firstLink : undefined}
          type="button" key={id} title={layout === 'sidebar' && collapsed ? text : undefined}
          aria-current={id === page ? 'page' : undefined} onClick={() => select(id)}>
          <Icon size={18} aria-hidden="true" /><span>{text}</span>
        </button>)}
      </div>)}
      {link && <div className="nav-group nav-switch"><a href={link.href} title={layout === 'sidebar' && collapsed ? link.label : undefined}>
        <link.icon size={18} aria-hidden="true" /><span>{link.label}</span><ChevronRight className="nav-arrow" size={15} aria-hidden="true" />
      </a></div>}
    </nav>
    {layout === 'sidebar' ? <div className="sidebar-footer sidebar-version" title={versionTitle ? `${versionText} · ${versionTitle}` : versionText}>
      <span className={`status-dot ${online ? 'status-dot--ok' : 'status-dot--warn'}`} aria-hidden="true" />
      <span className="sidebar-version-name">Yingdu</span>
      <code className="sidebar-version-tag tabular">{collapsed ? shortVersion : versionText}</code>
    </div> : <div className="sidebar-footer">
      <span className="avatar" aria-hidden="true">{initial}</span>
      <div className="identity"><strong title={profile.username}>{profile.username}</strong><small>{profile.server}</small></div>
    </div>}
  </aside>;

  const overlay = menu && <button type="button" className="menu-overlay" aria-label="关闭导航" tabIndex={-1} onClick={() => {
    setMenu(false);
    menuButton.current?.focus();
  }} />;

  if (layout === 'topnav') {
    return <div className="shell shell--topnav" onKeyDown={(event) => {
      if (event.key === 'Escape' && menu) {
        setMenu(false);
        menuButton.current?.focus();
      }
    }}>
      <a className="skip-link" href="#main">跳到主要内容</a>
      <header className="topnav">
        <div className="topnav-inner">
          <div className="topnav-left">
            <Button ref={menuButton} className="icon-button topnav-menu-button" variant="ghost" icon={menu ? X : Menu}
              aria-label={menu ? '关闭导航' : '打开导航'} aria-controls="workspace-navigation" aria-expanded={menu}
              onClick={() => setMenu(!menu)} />
            <Brand label={label} minimal />
          </div>
          <nav className="topnav-links" aria-label={label}>
            {allItems.map(({ id, label: text, shortLabel }) => (
              <button type="button" key={id} aria-current={id === page ? 'page' : undefined} onClick={() => select(id)}>
                <span>{shortLabel ?? text}</span>
              </button>
            ))}
          </nav>
          <div className="topnav-right">
            {link && <a className="button button--ghost topnav-switch" href={link.href}>
              <link.icon size={15} aria-hidden="true" /><span>{link.label}</span>
            </a>}
            {tools}
            <ThemeButton {...theme} />
            <span className="topbar-divider" aria-hidden="true" />
            <button type="button" className="topnav-user" title={`${profile.username} · ${profile.server || '本地'}`}
              onClick={() => select('account')}>
              <span className="avatar" aria-hidden="true">{initial}</span>
            </button>
            <Button variant="ghost" icon={LogOut} className="icon-button" aria-label="退出登录" title="退出登录" onClick={onLogout} />
          </div>
        </div>
      </header>
      {drawer}
      {overlay}
      <main className="content content--portal" id="main" ref={main} tabIndex={-1}>{children}</main>
    </div>;
  }

  return <div className={`shell ${collapsed ? 'shell--collapsed' : ''}`} onKeyDown={(event) => {
    if (event.key === 'Escape' && menu) {
      setMenu(false);
      menuButton.current?.focus();
    }
  }}>
    <a className="skip-link" href="#main">跳到主要内容</a>
    {drawer}
    {overlay}
    <div className="workspace">
      <header className="topbar">
        <Button ref={menuButton} className="icon-button menu-button" variant="ghost" icon={menu ? X : Menu}
          aria-label={menu ? '关闭导航' : '打开导航'} aria-controls="workspace-navigation" aria-expanded={menu}
          onClick={() => setMenu(!menu)} />
        <div className="topbar-path"><span>{label}</span><ChevronRight size={14} aria-hidden="true" /><strong>{active.label}</strong></div>
        <div className="topbar-actions">
          {tools}
          <ThemeButton {...theme} />
          <span className="topbar-divider" aria-hidden="true" />
          <AccountMenu profile={profile} link={link} onLogout={onLogout} />
        </div>
      </header>
      <main className="content" id="main" ref={main} tabIndex={-1}>{children}</main>
    </div>
  </div>;
}

export function PageHeading({ eyebrow, title, description, actions }) {
  return <div className="page-heading">
    <div>
      {eyebrow && <p className="page-eyebrow">{eyebrow}</p>}
      <h1>{title}</h1>
      {description && <p className="page-description">{description}</p>}
    </div>
    {actions && <div className="actions page-actions">{actions}</div>}
  </div>;
}

export function Panel({ title, actions, children, className = '', tone = '', seamless = false }) {
  const classes = ['panel', tone && `panel--${tone}`, seamless && 'panel--seamless', className].filter(Boolean).join(' ');
  return <section className={classes}>
    <header className="panel-heading"><h2>{title}</h2>{actions && <div className="actions">{actions}</div>}</header>
    {children}
  </section>;
}

export function Metric({ label, value, sub, icon: Icon, tone = 'sky' }) {
  return <div className={`metric metric--${tone}`}>
    <div className="metric-head">
      <span className="metric-label">{label}</span>
      {Icon && <Icon className="metric-glyph" size={15} aria-hidden="true" />}
    </div>
    <strong className="tabular">{value}</strong>
    {sub && <span className="metric-sub">{sub}</span>}
  </div>;
}

export function Feedback({ children, tone = 'error' }) {
  return children ? <p className={`feedback feedback--${tone}`} role={tone === 'error' ? 'alert' : 'status'}>
    {tone === 'error' && <CircleAlert size={17} aria-hidden="true" />}{children}
  </p> : null;
}

export function Empty({ children, icon: Icon }) {
  return <div className="empty">{Icon && <span className="empty-icon"><Icon size={24} aria-hidden="true" /></span>}<p>{children}</p></div>;
}

export function DashedEmpty({ icon: Icon, title, description }) {
  return <div className="empty-state">
    {Icon && <Icon className="empty-state-icon" size={22} aria-hidden="true" />}
    <strong>{title}</strong>
    {description && <p>{description}</p>}
  </div>;
}

export function ResourceState({ resource, loading, children }) {
  if (resource.error && !resource.loading && !resource.data) {
    return <div className="resource-error"><Feedback>{resource.error}</Feedback><Button onClick={resource.refresh}>重试</Button></div>;
  }
  if (!resource.data) return <p className="loading" role="status">{loading}</p>;
  return children(resource.data);
}

export function Field({ label, hint, children, className = '' }) {
  const id = useId();
  const hintId = id + '-hint';
  return <div className={`field ${className}`}>
    <label htmlFor={id}>{label}</label>
    {cloneElement(children, { id, 'aria-describedby': hint ? hintId : undefined })}
    {hint && <small id={hintId}>{hint}</small>}
  </div>;
}

export function Check({ children, ...props }) {
  return <label className="check"><input type="checkbox" {...props} /><span>{children}</span></label>;
}

export function Badge({ tone = 'neutral', children }) {
  return <span className={`badge badge--${tone}`}>{children}</span>;
}

export const REQUEST_STATES = { pending: '待处理', approved: '已通过', fulfilled: '已完成', rejected: '未通过' };
const requestTone = { pending: 'warning', approved: 'info', fulfilled: 'success', rejected: 'error' };

export function RequestBadge({ status }) {
  return <Badge tone={requestTone[status]}>{REQUEST_STATES[status] ?? status}</Badge>;
}

export function Pagination({ page, pages, onChange, disabled }) {
  if (pages <= 1) return null;
  return <nav className="pagination" aria-label="分页">
    <Button aria-label="上一页" icon={ChevronLeft} className="icon-button" disabled={disabled || page <= 1} onClick={() => onChange(page - 1)} />
    <span>第 {page} / {pages} 页</span>
    <Button aria-label="下一页" icon={ChevronRight} className="icon-button" disabled={disabled || page >= pages} onClick={() => onChange(page + 1)} />
  </nav>;
}

export function Modal({ title, onClose, children, compact = false, busy = false, className = '' }) {
  const dialog = useRef(null);
  const previous = useRef(null);
  const heading = useId();
  useLayoutEffect(() => {
    const node = dialog.current;
    previous.current = document.activeElement;
    node.showModal();
    node.querySelector('[data-initial-focus]')?.focus();
    return () => {
      node.close();
      previous.current?.focus();
    };
  }, []);
  return <dialog ref={dialog} className={`modal ${compact ? 'modal--compact' : ''} ${className}`} aria-labelledby={heading}
    onClick={(event) => { if (event.target === dialog.current && !busy) onClose(); }}
    onCancel={(event) => { event.preventDefault(); if (!busy) onClose(); }}>
    <header><h2 id={heading}>{title}</h2>
      <Button className="icon-button" icon={X} variant="ghost" aria-label="关闭" onClick={onClose} disabled={busy} />
    </header>
    {children}
  </dialog>;
}

export function Confirm({ title, message, onClose, onConfirm, busy, action = '确认' }) {
  return <Modal title={title} compact onClose={onClose} busy={busy}>
    <div className="modal-body">{message}</div>
    <footer><Button data-initial-focus onClick={onClose} disabled={busy}>取消</Button>
      <Button variant="danger" onClick={onConfirm} disabled={busy}>{busy ? '正在处理…' : action}</Button></footer>
  </Modal>;
}

export function Table({ columns, children, label }) {
  return <div className="table-scroll" role="region" tabIndex={0} aria-label={label}>
    <table><thead><tr>{columns.map((column) => <th scope="col" key={column}>{column}</th>)}</tr></thead>
      <tbody>{children}</tbody></table>
  </div>;
}

export function duration(seconds) {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds % 3600 / 60);
  if (hours) return `${hours} 小时 ${minutes} 分`;
  if (minutes) return `${minutes} 分 ${seconds % 60} 秒`;
  return `${seconds} 秒`;
}
