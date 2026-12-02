import { cloneElement, useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { ChevronLeft, ChevronRight, CircleAlert, Clapperboard, LogOut, Menu, Moon, Sun, X } from 'lucide-react';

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
      const saved = localStorage.getItem('pley302_theme');
      if (saved === 'light' || saved === 'dark') return saved;
    } catch {
      // Use the browser preference if storage is unavailable.
    }
    return matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  });
  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);
  function toggle() {
    const next = theme === 'dark' ? 'light' : 'dark';
    setTheme(next);
    try {
      localStorage.setItem('pley302_theme', next);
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

export function Brand({ label }) {
  return <div className="brand">
    <span className="brand-mark"><Clapperboard aria-hidden="true" size={23} /></span>
    <span className="brand-name"><strong>pley302</strong><small>{label}</small></span>
  </div>;
}

export function ThemeButton({ theme, toggle }) {
  const label = theme === 'dark' ? '切换到浅色主题' : '切换到深色主题';
  return <Button icon={theme === 'dark' ? Sun : Moon} variant="ghost" className="icon-button"
    title={label} aria-label={label} onClick={toggle} />;
}

export function Shell({ label, groups, page, onNavigate, profile, link, theme, onLogout, children }) {
  const [menu, setMenu] = useState(false);
  const main = useRef(null);
  const menuButton = useRef(null);
  const firstLink = useRef(null);
  const active = groups.flatMap((group) => group.items).find((item) => item.id === page);
  useEffect(() => {
    if (menu) firstLink.current?.focus();
  }, [menu]);

  function select(next) {
    setMenu(false);
    if (next !== page) {
      onNavigate(next);
      window.scrollTo(0, 0);
    }
    main.current?.focus({ preventScroll: true });
  }

  return <div className="shell" onKeyDown={(event) => {
    if (event.key === 'Escape' && menu) {
      setMenu(false);
      menuButton.current?.focus();
    }
  }}>
    <a className="skip-link" href="#main">跳到主要内容</a>
    <aside className={`sidebar ${menu ? 'sidebar--open' : ''}`} id="workspace-navigation">
      <Brand label={label} />
      <nav aria-label={label}>
        {groups.map((group, groupIndex) => <div className="nav-group" key={group.label ?? group.items[0].id}>
          {group.label && <p>{group.label}</p>}
          {group.items.map(({ id, label: text, icon: Icon }, index) => <button
            ref={groupIndex === 0 && index === 0 ? firstLink : undefined}
            type="button" key={id} aria-current={id === page ? 'page' : undefined} onClick={() => select(id)}>
            <Icon size={18} aria-hidden="true" /><span>{text}</span>
          </button>)}
        </div>)}
        {link && <div className="nav-group nav-switch"><a href={link.href}>
          <link.icon size={18} aria-hidden="true" /><span>{link.label}</span><ChevronRight className="nav-arrow" size={15} aria-hidden="true" />
        </a></div>}
      </nav>
      <div className="sidebar-footer">
        <span className="avatar" aria-hidden="true">{[...profile.username][0]?.toUpperCase() || 'P'}</span>
        <div className="identity"><strong title={profile.username}>{profile.username}</strong><small>{profile.server}</small></div>
        <ThemeButton {...theme} />
      </div>
    </aside>
    {menu && <button type="button" className="menu-overlay" aria-label="关闭导航" tabIndex={-1} onClick={() => {
      setMenu(false);
      menuButton.current?.focus();
    }} />}
    <div className="workspace">
      <header className="topbar">
        <Button ref={menuButton} className="icon-button menu-button" variant="ghost" icon={menu ? X : Menu}
          aria-label={menu ? '关闭导航' : '打开导航'} aria-controls="workspace-navigation" aria-expanded={menu}
          onClick={() => setMenu(!menu)} />
        <div className="topbar-path"><span>{label}</span><ChevronRight size={14} aria-hidden="true" /><strong>{active.label}</strong></div>
        <div className="topbar-actions"><Button variant="ghost" icon={LogOut} onClick={onLogout}>退出</Button></div>
      </header>
      <main className="content" id="main" tabIndex={-1}>{children}</main>
    </div>
  </div>;
}

export function PageHeading({ title, description, actions }) {
  return <div className="page-heading">
    <div><h1>{title}</h1>{description && <p>{description}</p>}</div>
    {actions && <div className="actions page-actions">{actions}</div>}
  </div>;
}

export function Panel({ title, actions, children, className = '' }) {
  return <section className={`panel ${className}`}>
    <header className="panel-heading"><h2>{title}</h2>{actions && <div className="actions">{actions}</div>}</header>
    {children}
  </section>;
}

export function Metric({ label, value, icon: Icon }) {
  return <div className="metric">
    <div className="metric-label"><Icon size={17} aria-hidden="true" />{label}</div>
    <strong>{value}</strong>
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

export function ResourceState({ resource, loading, children }) {
  if (resource.error && !resource.loading) {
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

export function Modal({ title, onClose, children, compact = false, busy = false }) {
  const dialog = useRef(null);
  const previous = useRef(null);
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
  return <dialog ref={dialog} className={compact ? 'modal modal--compact' : 'modal'} aria-labelledby="dialog-title"
    onCancel={(event) => { event.preventDefault(); if (!busy) onClose(); }}>
    <header><h2 id="dialog-title">{title}</h2>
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
