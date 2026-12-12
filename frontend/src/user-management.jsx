import { useEffect, useState } from 'react';
import { Cloud, KeyRound, ListFilter, Play, Plus, RefreshCw, Users, X } from 'lucide-react';
import { LivePlayback } from './live-playback.jsx';
import { adminApi } from './admin-api.js';
import { SelectMenu } from './select-menu.jsx';
import {
  Badge, Button, Check, Confirm, Empty, Feedback, Field, Metric, Modal, PageHeading, Pagination,
  Panel, ResourceState, Table, useResource, useToast,
} from './shared.jsx';

const root = '/api/v1/accounts';
const noAccess = { all_libraries: false, library_ids: [] };
const tabs = { users: '用户账号', templates: '开户模板', playback: '实时播放', agents: '播放器 UA' };
const permissionFields = [
  ['remote_access', '远程访问'], ['playback', '媒体播放'], ['downloads', '下载媒体'],
  ['video_transcoding', '视频转码'], ['audio_transcoding', '音频转码'], ['remuxing', '转封装'],
  ['hidden', '隐藏登录名单'],
];
const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'short', timeStyle: 'short' });

function dateLabel(value) {
  const date = value == null ? null : new Date(value);
  return date && Number.isFinite(date.getTime()) ? dateFormat.format(date) : '—';
}

function dateInput(value) {
  if (value == null) return '';
  const date = new Date(value);
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

function stateOf(user) {
  if (user.disabled) return ['停用', 'neutral'];
  if (user.expire_at != null && user.expire_at <= Date.now()) return ['已到期', 'error'];
  return ['可访问', 'success'];
}

export function UserManagement({ onServers, onSettings }) {
  const sources = useResource(adminApi, root);
  const servers = sources.data?.items ?? [];
  const [selected, setSelected] = useState(null);
  const port = servers.find((server) => server.port === selected)?.port ?? servers[0]?.port;
  const [tab, setTab] = useState('users');

  return <>
    <PageHeading eyebrow="ACCOUNTS" title="用户管理" actions={servers.length > 1 && <SelectMenu aria-label="媒体服务器"
      value={port} options={servers.map((server) => [server.port, server.name])} onChange={setSelected} />} />
    <ResourceState resource={sources} loading="正在读取媒体服务器…">{() => port == null
      ? <Empty icon={Users}>请先启用一台媒体服务器。</Empty>
      : <ServerAccounts key={port} port={port} tab={tab} onTab={setTab} onServers={onServers} onSettings={onSettings} />}</ResourceState>
  </>;
}

function ServerAccounts({ port, tab, onTab, onServers, onSettings }) {
  const path = root + '/' + port;
  const connection = useResource(adminApi, path);
  const users = useResource(adminApi, connection.data?.configured && ['users', 'templates'].includes(tab) ? path + '/users' : null);
  const templates = useResource(adminApi, tab === 'users' || tab === 'templates' ? path + '/templates' : null);
  const active = useResource(adminApi, path + '/playback');

  useEffect(() => {
    function update() { if (!document.hidden) active.refresh(); }
    const timer = setInterval(update, 15000);
    document.addEventListener('visibilitychange', update);
    return () => {
      clearInterval(timer);
      document.removeEventListener('visibilitychange', update);
    };
  }, [active.refresh]);

  const configured = connection.data?.configured;
  return <ResourceState resource={connection} loading="正在读取管理配置…">{({ rules, bound_accounts, bound_guangya }) => <>
    <div className="metric-row metric-row--4">
      <Metric label="正在播放" value={active.data?.streams ?? '—'} icon={Play} tone="sky" />
      <Metric label="正在观看的用户" value={active.data?.viewers ?? '—'} icon={Users} tone="emerald" />
      <Metric label="已绑定个人 115" value={bound_accounts ?? '—'} icon={Cloud} tone="violet" />
      <Metric label="已绑定光鸭" value={bound_guangya ?? '—'} icon={Cloud} tone="amber" />
    </div>
    <div className="tab-strip">
      <nav aria-label="用户管理分类" className="tab-strip-nav">
        {Object.entries(tabs).map(([key, label]) => <button type="button" key={key}
          aria-pressed={key === tab} onClick={() => onTab(key)}>{label}</button>)}
      </nav>
      {!configured && <Button icon={KeyRound} onClick={onServers}>前往服务器配置</Button>}
    </div>

    {tab === 'users' && (!configured ? <Panel title="上游账号">
      <Empty icon={KeyRound}>在「服务器 → 编辑」填写上游管理 API Key，即可开户和编辑媒体库权限。</Empty>
    </Panel> : <AccountsTable path={path} users={users} templates={templates.data?.items ?? []} />)}
    {tab === 'templates' && <Templates path={path} resource={templates} libraries={users.data?.libraries ?? []}
      users={users.data?.items ?? []} />}
    {tab === 'playback' && <LivePlayback resource={active} path={path} onSettings={onSettings} />}
    {tab === 'agents' && <PlayerRules path={path} initial={rules} observed={active.data?.observed_agents ?? []}
      onSaved={connection.refresh} />}
  </>}</ResourceState>;
}

function AccountsTable({ path, users, templates }) {
  const [filter, setFilter] = useState('');
  const [bindingFilter, setBindingFilter] = useState('all');
  const [page, setPage] = useState(1);
  const [editing, setEditing] = useState(null);
  const items = users.data?.items ?? [];
  const libraries = users.data?.libraries ?? [];
  const matches = items.filter((user) => user.username.toLocaleLowerCase().includes(filter.trim().toLocaleLowerCase())
    && (bindingFilter === 'all'
      || (bindingFilter === 'p115' && Boolean(user.binding))
      || (bindingFilter === 'guangya' && Boolean(user.guangya_binding))
      || (bindingFilter === 'bound' && Boolean(user.binding || user.guangya_binding))
      || (bindingFilter === 'unbound' && !user.binding && !user.guangya_binding)));
  const pages = Math.max(1, Math.ceil(matches.length / 30));
  const current = Math.min(pages, page);
  const names = new Map(libraries.map((library) => [library.id, library.name]));
  return <Panel title="上游账号" actions={<>
    <Button icon={RefreshCw} aria-label="刷新账号" disabled={users.loading} onClick={users.refresh} />
    <Button icon={Plus} variant="primary" disabled={!users.data} onClick={() => setEditing({})}>注册账号</Button>
  </>}>
    <ResourceState resource={users} loading="正在读取上游账号…">{() => <>
      <div className="panel-body account-admin-search">
        <label className="search-field"><ListFilter size={16} aria-hidden="true" />
          <input type="search" aria-label="搜索用户名" placeholder="搜索用户名…" value={filter}
            onChange={(event) => { setFilter(event.target.value); setPage(1); }} />
        </label>
        <div className="segments" role="group" aria-label="筛选个人网盘绑定">
          {[['all', '全部'], ['p115', '115'], ['guangya', '光鸭'], ['unbound', '未绑定']].map(([value, label]) => (
            <button type="button" key={value} aria-pressed={bindingFilter === value}
              onClick={() => { setBindingFilter(value); setPage(1); }}>{label}</button>
          ))}
        </div>
        <small className="muted tabular">共 {matches.length} 个账号</small>
      </div>
      {matches.length ? <Table label="媒体账号" columns={['用户名', '状态', '到期时间', '媒体库', '个人 115', '个人光鸭', '最近活动', '操作']}>
        {matches.slice((current - 1) * 30, current * 30).map((user) => {
          const [status, tone] = stateOf(user);
          return <tr key={user.id}>
            <td><strong>{user.username}</strong>{user.is_admin && <small>管理员</small>}</td>
            <td><Badge tone={tone}>{status}</Badge></td>
            <td>{user.expire_at == null ? '长期有效' : dateLabel(user.expire_at)}</td>
            <td className="account-library-cell">{user.access.all_libraries ? '全部媒体库' : user.access.library_ids.map((id) => names.get(id) || '已移除的库').join('、') || '无'}</td>
            <td><Badge tone={user.binding ? 'success' : 'neutral'}>{user.binding ? '已绑定' : '待绑定'}</Badge>
              {user.binding?.folder && <small title={user.binding.folder}>{user.binding.folder}</small>}</td>
            <td><Badge tone={user.guangya_binding ? 'success' : 'neutral'}>{user.guangya_binding ? '已绑定' : '待绑定'}</Badge>
              {user.guangya_binding?.folder && <small title={user.guangya_binding.folder}>{user.guangya_binding.folder}</small>}</td>
            <td>{dateLabel(user.last_activity)}</td>
            <td>{user.editable ? <Button aria-label={'编辑 ' + user.username} onClick={() => setEditing(user)}>编辑</Button> : '—'}</td>
          </tr>;
        })}
      </Table> : <Empty>{filter || bindingFilter !== 'all' ? '没有匹配的账号。' : '上游暂无账号。'}</Empty>}
      <Pagination page={current} pages={pages} onChange={setPage} />
    </>}</ResourceState>
    {editing && <AccountEditor path={path} user={editing} templates={templates} libraries={libraries}
      onClose={() => setEditing(null)} onSaved={() => { setEditing(null); users.refresh(); }} />}
  </Panel>;
}

function LibraryOptions({ access, libraries, onChange, disabled }) {
  return <fieldset className="account-library-options" disabled={disabled}>
    <legend>可访问的媒体库</legend>
    <Check checked={access.all_libraries} onChange={(event) => onChange({ ...access, all_libraries: event.target.checked })}>
      全部媒体库
    </Check>
    {!access.all_libraries && (libraries.length ? <div className="account-library-list">
      {libraries.map((library) => <Check key={library.id} checked={access.library_ids.includes(library.id)} onChange={(event) => {
        const library_ids = event.target.checked ? [...access.library_ids, library.id] : access.library_ids.filter((id) => id !== library.id);
        onChange({ all_libraries: false, library_ids });
      }}>{library.name}</Check>)}
    </div> : <small className="muted">暂无可选媒体库。</small>)}
  </fieldset>;
}

function PermissionOptions({ permissions, onChange, disabled, expanded = false }) {
  const [open, setOpen] = useState(expanded);
  function set(name, value) { onChange({ ...permissions, [name]: value }); }
  return <details className="account-permissions" open={open} onToggle={(event) => setOpen(event.currentTarget.open)}>
    <summary>播放与功能权限</summary>
    <div className="form-grid">
      {permissionFields.map(([key, label]) => <Field key={key} label={label}>
        <SelectMenu value={permissions[key] == null ? '' : String(permissions[key])}
          options={[['', '沿用上游'], ['true', '开启'], ['false', '关闭']]} disabled={disabled}
          onChange={(value) => set(key, value === '' ? null : value === 'true')} />
      </Field>)}
      <Field label="上游并发路数" hint="留空沿用上游。填 0 表示不限。">
        <input type="number" min="0" max="99" value={permissions.concurrent_streams ?? ''} disabled={disabled}
          onChange={(event) => set('concurrent_streams', event.target.value === '' ? null : Number(event.target.value))} />
      </Field>
      <Field label="远程流媒体码率（kbps）" hint="留空沿用上游。填 0 表示不限。">
        <input type="number" min="0" max="1000000" value={permissions.remote_bitrate_kbps ?? ''} disabled={disabled}
          onChange={(event) => set('remote_bitrate_kbps', event.target.value === '' ? null : Number(event.target.value))} />
      </Field>
    </div>
    <small className="muted">转码、码率和并发限制由上游执行，网盘直链由播放器直接访问。</small>
  </details>;
}

function AccountEditor({ path, user, templates, libraries, onClose, onSaved }) {
  const creating = !user.id;
  const [template, setTemplate] = useState('');
  const [access, setAccess] = useState(user.access ?? noAccess);
  const [permissions, setPermissions] = useState(user.permissions ?? {});
  const [expires, setExpires] = useState(dateInput(user.expire_at));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const toast = useToast();

  function applyTemplate(id) {
    setTemplate(id);
    const selected = templates.find((item) => item.id === id);
    if (!selected) return;
    setAccess({ all_libraries: selected.all_libraries, library_ids: selected.library_ids });
    setPermissions(selected.permissions ?? {});
    setExpires(dateInput(selected.valid_days == null ? null : Date.now() + selected.valid_days * 86_400_000));
  }

  async function submit(event) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    setBusy(true);
    setError('');
    try {
      const body = { expire_at: expires ? new Date(expires).getTime() : null, access };
      if (creating) {
        body.username = form.get('username');
        body.password = form.get('password');
        body.permissions = permissions;
      } else {
        if (JSON.stringify(user.access) === JSON.stringify(access)) delete body.access;
        const overrides = Object.fromEntries(Object.entries(permissions).filter(([key, value]) => value != null && value !== user.permissions?.[key]));
        if (Object.keys(overrides).length) body.permissions = overrides;
      }
      await adminApi(creating ? path : path + '/users/' + encodeURIComponent(user.id), { method: creating ? 'POST' : 'PUT', body });
      toast(creating ? '账号已创建' : '账号已更新', 'success');
      onSaved();
    } catch (err) {
      setError(err.message);
    } finally {
      setBusy(false);
    }
  }

  return <Modal title={creating ? '注册媒体账号' : '编辑 ' + user.username} onClose={onClose} busy={busy} compact>
    <form onSubmit={submit}>
      <div className="modal-body form-stack">
        {creating && <>
          <Field label="用户名"><input name="username" required maxLength={128} disabled={busy} data-initial-focus /></Field>
          <Field label="初始密码"><input type="password" name="password" required maxLength={1024} autoComplete="new-password" disabled={busy} /></Field>
          {templates.length > 0 && <Field label="开户模板">
            <SelectMenu value={template} options={[['', '手动设置'], ...templates.map((item) => [item.id, item.name])]}
              disabled={busy} onChange={applyTemplate} />
          </Field>}
        </>}
        <Field label="到期时间" hint="使用浏览器所在时区，留空长期有效。到期后限制通过映渡登录和发起播放。">
          <input type="datetime-local" value={expires} disabled={busy} onChange={(event) => setExpires(event.target.value)} />
        </Field>
        <LibraryOptions access={access} libraries={libraries} onChange={setAccess} disabled={busy} />
        <PermissionOptions permissions={permissions} onChange={setPermissions} disabled={busy} />
        {!creating && <>
          <div className="account-binding-summary">
            <strong>个人 115</strong>
            <Badge tone={user.binding ? 'success' : 'neutral'}>{user.binding ? '已绑定' : '待绑定'}</Badge>
            {user.binding?.folder && <small>{user.binding.folder}</small>}
          </div>
          <div className="account-binding-summary">
            <strong>个人光鸭</strong>
            <Badge tone={user.guangya_binding ? 'success' : 'neutral'}>{user.guangya_binding ? '已绑定' : '待绑定'}</Badge>
            {user.guangya_binding?.folder && <small>{user.guangya_binding.folder}</small>}
          </div>
        </>}
        <Feedback>{error}</Feedback>
      </div>
      <footer><Button onClick={onClose} disabled={busy}>取消</Button>
        <Button type="submit" variant="primary" disabled={busy}>{busy ? '正在保存…' : creating ? '创建账号' : '保存账号'}</Button></footer>
    </form>
  </Modal>;
}

function Templates({ path, resource, libraries, users }) {
  const [editing, setEditing] = useState(null);
  const [removing, setRemoving] = useState(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const toast = useToast();
  function saved(message) {
    setEditing(null);
    setRemoving(null);
    resource.refresh();
    toast(message, 'success');
  }

  async function remove() {
    setBusy(true);
    setError('');
    try {
      await adminApi(path + '/templates/' + removing.id, { method: 'DELETE' });
      saved('模板已删除');
    } catch (err) {
      setError(err.message);
    } finally {
      setBusy(false);
    }
  }

  return <Panel title="开户模板" actions={<Button icon={Plus} variant="primary" onClick={() => setEditing({})}>新建模板</Button>}>
    <ResourceState resource={resource} loading="正在读取模板…">{({ items }) => items.length
      ? <div className="template-grid">{items.map((item) => {
        const permCount = Object.values(item.permissions ?? {}).filter((value) => value != null).length;
        return <article className="template-card" key={item.id}>
          <header>
            <div>
              <h3>{item.name}</h3>
              {item.note && <p className="muted">{item.note}</p>}
            </div>
            <Badge tone={item.valid_days == null ? 'info' : 'neutral'}>{item.valid_days == null ? '长期有效' : item.valid_days + ' 天'}</Badge>
          </header>
          <div className="template-meta">
            <span>{item.all_libraries ? '全部媒体库' : item.library_ids.length + ' 个媒体库'}</span>
            <span>{permCount ? permCount + ' 项权限覆盖' : '默认权限'}</span>
          </div>
          <footer className="actions">
            <Button aria-label={'编辑模板 ' + item.name} onClick={() => setEditing(item)}>编辑</Button>
            <Button variant="ghost" aria-label={'删除模板 ' + item.name} onClick={() => { setError(''); setRemoving(item); }}>删除</Button>
          </footer>
        </article>;
      })}</div> : <Empty>暂无模板，可保存常用的有效期和媒体库权限。</Empty>}
    </ResourceState>
    {editing && <TemplateEditor path={path} item={editing} libraries={libraries} users={users} onClose={() => setEditing(null)} onSaved={() => saved('模板已保存')} />}
    {removing && <Confirm title="删除开户模板" message={<><p>删除「{removing.name}」？</p><Feedback>{error}</Feedback></>}
      action="删除" busy={busy} onClose={() => setRemoving(null)} onConfirm={remove} />}
  </Panel>;
}

function TemplateEditor({ path, item, libraries, users, onClose, onSaved }) {
  const [access, setAccess] = useState(item.id ? { all_libraries: item.all_libraries, library_ids: item.library_ids } : noAccess);
  const [permissions, setPermissions] = useState(item.permissions ?? {});
  const [source, setSource] = useState('');
  const sources = users.filter((user) => user.editable && !user.is_admin);
  function copyFrom(id) {
    setSource(id);
    const user = sources.find((user) => user.id === id);
    if (!user) return;
    setAccess(user.access);
    setPermissions(user.permissions ?? {});
  }
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  async function submit(event) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    setBusy(true);
    setError('');
    try {
      await adminApi(path + '/templates' + (item.id ? '/' + item.id : ''), {
        method: item.id ? 'PUT' : 'POST',
        body: { name: form.get('name'), note: form.get('note'), valid_days: form.get('days') ? Number(form.get('days')) : null, ...access, permissions },
      });
      onSaved();
    } catch (err) {
      setError(err.message);
    } finally {
      setBusy(false);
    }
  }
  return <Modal title={item.id ? '编辑开户模板' : '新建开户模板'} compact busy={busy} onClose={onClose}>
    <form onSubmit={submit}>
      <div className="modal-body form-stack">
        <Field label="模板名称"><input name="name" defaultValue={item.name} required autoComplete="off" maxLength={128} disabled={busy} data-initial-focus /></Field>
        <Field label="模板说明"><input name="note" defaultValue={item.note} maxLength={200} disabled={busy} /></Field>
        {sources.length > 0 && <Field label="从现有用户复制" hint="复制该用户的媒体库和下方权限。复制后可以逐项修改。">
          <SelectMenu value={source} disabled={busy} onChange={copyFrom}
            options={[['', '手动配置'], ...sources.map((user) => [user.id, user.username])]} />
        </Field>}
        <Field label="有效期（天）" hint="从开户时间起算。留空长期有效。">
          <input name="days" type="number" min="1" max="3650" defaultValue={item.valid_days} disabled={busy} />
        </Field>
        <LibraryOptions access={access} libraries={libraries} onChange={setAccess} disabled={busy} />
        <PermissionOptions permissions={permissions} onChange={setPermissions} disabled={busy} expanded />
        <Feedback>{error}</Feedback>
      </div>
      <footer><Button onClick={onClose} disabled={busy}>取消</Button>
        <Button type="submit" variant="primary" disabled={busy}>{busy ? '正在保存…' : '保存模板'}</Button></footer>
    </form>
  </Modal>;
}

const agentLabels = { allow: '允许', block: '拦截' };
const agentEncoder = new TextEncoder();
const foldAgent = (value) => value.replace(/[A-Z]/g, (letter) => letter.toLowerCase());

function savedAgents(value) {
  const seen = new Set();
  return value.split(/\r?\n/).map((agent) => agent.trim()).filter((agent) => {
    const key = foldAgent(agent);
    if (!key || seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

function PlayerRules({ path, initial, observed, onSaved }) {
  const [draft, setDraft] = useState(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const stored = { allow: savedAgents(initial.allow), block: savedAgents(initial.block) };
  const current = draft ?? stored;
  const dirty = current.allow.join('\n') !== stored.allow.join('\n') || current.block.join('\n') !== stored.block.join('\n');
  const toast = useToast();

  function contains(kind, value) {
    return current[kind].some((agent) => foldAgent(agent) === foldAgent(value.trim()));
  }

  function add(kind, value) {
    const agent = value.trim();
    if (!agent) return '请输入一个 UA 片段。';
    if (/\p{Cc}/u.test(agent)) return '每次只能添加一条 UA 规则。';
    if (agentEncoder.encode(agent).length > 256) return '单条 UA 最多 256 字节，请缩短片段。';
    if (contains(kind, agent)) return '该列表中已有这条 UA。';
    const next = [...current[kind], agent];
    if (agentEncoder.encode(next.join('\n')).length > 8192) return '该列表已达容量上限，请先移除一条规则。';
    setDraft({ ...current, [kind]: next });
    return '';
  }

  function remove(kind, rule) {
    setDraft({ ...current, [kind]: current[kind].filter((item) => item !== rule) });
    setError('');
  }

  async function save() {
    setBusy(true);
    setError('');
    try {
      await adminApi(path + '/agents', { method: 'PUT', body: { allow: current.allow.join('\n'), block: current.block.join('\n') } });
      onSaved();
      toast('播放器 UA 规则已应用', 'success');
    } catch (err) {
      setError(err.message);
    } finally {
      setBusy(false);
    }
  }

  return <div className="account-rule-layout">
    <Panel title="播放规则" actions={<Button variant="primary" onClick={save} disabled={busy || !dirty}>
      {busy ? '正在应用…' : '保存播放规则'}
    </Button>}>
      <div className="panel-body form-stack">
        <AgentRuleList kind="allow" rules={current.allow} busy={busy} onAdd={add} onRemove={remove}>
          允许列表为空时，未被拦截的播放器均可播放。
        </AgentRuleList>
        <AgentRuleList kind="block" rules={current.block} busy={busy} onAdd={add} onRemove={remove}>
          拦截优先。规则按 UA 片段匹配，忽略大小写。
        </AgentRuleList>
        <Feedback>{error}</Feedback>
      </div>
    </Panel>
    <Panel title="正在播放的播放器 UA">
      {observed.length ? <ul className="account-agent-list">{observed.map((agent) => <li key={agent}>
        <code>{agent}</code>
        <div className="actions">{Object.entries(agentLabels).map(([kind, label]) => <Button key={kind}
          disabled={busy || contains(kind, agent)} onClick={() => setError(add(kind, agent))}>
          {contains(kind, agent) ? '已加入' + label : '加到' + label}
        </Button>)}</div>
      </li>)}</ul> : <Empty>暂无经代理上报的播放器 UA。</Empty>}
    </Panel>
  </div>;
}

function AgentRuleList({ kind, rules, busy, onAdd, onRemove, children }) {
  const [value, setValue] = useState('');
  const [error, setError] = useState('');
  const label = agentLabels[kind];

  function submit(event) {
    event.preventDefault();
    const message = onAdd(kind, value);
    setError(message);
    if (!message) setValue('');
  }

  return <form className="agent-rule-group" onSubmit={submit}>
    <Field label={label + '列表'} hint={children}>
      <input value={value} placeholder="输入一个 UA 片段" autoComplete="off" spellCheck={false} maxLength={256}
        disabled={busy} onChange={(event) => { setValue(event.target.value); setError(''); }}
        onPaste={(event) => {
          if (/[\r\n]/.test(event.clipboardData.getData('text'))) {
            event.preventDefault();
            setError('每次只能粘贴一条 UA 规则。');
          }
        }} />
    </Field>
    <Button type="submit" className="agent-rule-add" icon={Plus} aria-label={'添加' + label + '规则'}
      disabled={busy || !value.trim()}>添加</Button>
    <Feedback>{error}</Feedback>
    {rules.length > 0 && <ul className={`rule-chips rule-chips--${kind}`} aria-label={label + '规则'}>
      {rules.map((rule) => <li key={rule}>
        <code>{rule}</code>
        <button type="button" className="rule-chip-remove" disabled={busy}
          aria-label={'移除' + label + '规则 ' + rule} onClick={() => onRemove(kind, rule)}>
          <X size={13} aria-hidden="true" />
        </button>
      </li>)}
    </ul>}
  </form>;
}
