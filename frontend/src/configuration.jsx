import { useState } from 'react';
import { Cloud, Plus, Server } from 'lucide-react';
import { adminApi } from './admin-api.js';
import {
  Badge, Button, Check, Confirm, Empty, Feedback, Field, Modal, PageHeading, Panel, ResourceState, Table,
} from './shared.jsx';

const cookiePlaceholder = 'UID=…; CID=…; SEID=…; KID=…';
const numericFields = [
  { key: 'url_reuse_seconds', label: '直链复用窗口（秒）', hint: '在此时间内，同一个文件复用刚换到的直链。' },
  { key: 'url_share_limit', label: '同一链接共享次数', hint: '突发并发超过此次数时换新链。', min: 1 },
  { key: 'file_id_ttl', label: '索引过期（秒）', hint: '填 0 表示索引永不过期。' },
  { key: 'relist_guard_seconds', label: '坏路径重列的最短间隔（秒）', hint: '避免反复查询刚读取过的目录。' },
  { key: 'redirect_cache_ttl', label: '直链缓存（秒）', hint: '直链记录在缓存列表中的保留时间。' },
  { key: 'mediasources_cache_ttl', label: '播放信息缓存（秒）', hint: '缓存 PlaybackInfo，减少对上游的请求。' },
];
const toggles = {
  prefetch: '播放前预热',
  verify_redirect: '直链验活',
  rewrite_cors_js: '修补网页播放器 CORS',
};

export function savePayload(settings) {
  const { server, p115 } = settings;
  const numbers = Object.fromEntries(numericFields.map(({ key, label, min = 0 }) => {
    const value = Number(server[key] || min);
    if (!Number.isSafeInteger(value) || value < min) throw new Error(label + '需要填写不小于 ' + min + ' 的整数。');
    return [key, value];
  }));
  return {
    tmdb_token: settings.tmdb_token?.trim() ?? '',
    server: {
      admin_token: server.admin_token?.trim() ?? '',
      admin_username: server.admin_username?.trim() ?? '',
      file_id_cache_file: server.file_id_cache_file?.trim() ?? '',
      ...numbers,
      prefetch: Boolean(server.prefetch),
      verify_redirect: Boolean(server.verify_redirect),
      rewrite_cors_js: Boolean(server.rewrite_cors_js),
    },
    p115: {
      cookie: p115.cookie?.trim() ?? '',
      user_agent: p115.user_agent?.trim() ?? '',
      api: p115.api || 'web',
      rapid_upload: {
        cookie: p115.rapid_upload?.cookie?.trim() ?? '',
        target_cid: String(p115.rapid_upload?.target_cid ?? '0').trim(),
        enabled: Boolean(p115.rapid_upload?.enabled),
      },
    },
    emby_servers: settings.emby_servers,
  };
}

const pages = {
  servers: ['SERVERS', '服务器', '管理媒体服务器、反代端口和路径规则。更改在「保存并应用」后生效。'],
  p115: ['CLOUD DRIVE', '115 网盘', '配置共用账号、秒传小号及个人绑定。更改在「保存并应用」后生效。'],
  settings: ['SETTINGS', '设置', '管理控制台访问、TMDB 凭据与缓存参数。'],
};

export function Configuration({ page, settings, resource, onEdit, saving, children }) {
  const [eyebrow, title, description] = pages[page];
  return <>
    <PageHeading eyebrow={eyebrow} title={title} description={description} />
    {!settings ? <ResourceState resource={resource} loading="正在读取配置…" /> : <fieldset className="configuration" disabled={saving}>
      {page === 'servers' && <Servers servers={settings.emby_servers} onEdit={onEdit} />}
      {page === 'p115' && <Drive settings={settings} onEdit={onEdit} />}
      {page === 'settings' && <Settings settings={settings} onEdit={onEdit} />}
    </fieldset>}
    {children}
  </>;
}

const defaultServer = { name: 'emby', host: 'http://127.0.0.1:8096', proxy_port: 8098, switch: true };

function Servers({ servers, onEdit }) {
  const [editing, setEditing] = useState(null);
  const [removing, setRemoving] = useState(null);

  return <Panel title="媒体服务器"
    actions={<Button icon={Plus} onClick={() => setEditing(-1)}>添加服务器</Button>}>
    {servers.length ? <div className="server-grid">{servers.map((server, index) => <article className="server-card" key={index}>
      <header>
        <span className="list-icon"><Server size={20} aria-hidden="true" /></span>
        <div><h3>{server.name || '未命名'}</h3><small>{server.host} → :{server.proxy_port}</small></div>
        <Badge tone={server.switch ? 'success' : 'neutral'}>{server.switch ? '已启用' : '已停用'}</Badge>
      </header>
      <dl>
        <div><dt>路径替换</dt><dd>{(server.filepath_mapping ?? '').split('\n').filter(Boolean).length} 条</dd></div>
        <div><dt>strm 目录</dt><dd>{(server.library_roots ?? '').split('\n').find(Boolean) || '—'}</dd></div>
        <div><dt>公网地址</dt><dd>{server.public_address || '—'}</dd></div>
      </dl>
      <footer className="actions">
        <Button onClick={() => setEditing(index)}>编辑</Button>
        <Button variant="ghost" onClick={() => onEdit((next) => { next.emby_servers[index].switch = !server.switch; })}>
          {server.switch ? '停用' : '启用'}
        </Button>
        <Button variant="ghost" onClick={() => setRemoving(index)}>删除</Button>
      </footer>
    </article>)}</div> : <Empty icon={Server}>还没有服务器。点击「添加服务器」创建配置。</Empty>}
    {editing != null && <ServerEditor server={servers[editing] ?? defaultServer} isNew={editing === -1} onClose={() => setEditing(null)}
      onSave={(server) => {
        onEdit((next) => {
          if (editing === -1) next.emby_servers.push(server);
          else next.emby_servers[editing] = server;
        });
        setEditing(null);
      }} />}
    {removing != null && <Confirm title="删除服务器" action="删除" message={<>删除「{servers[removing].name || '未命名'}」？保存并应用后会移除此服务器。</>}
      onClose={() => setRemoving(null)} onConfirm={() => {
        onEdit((next) => next.emby_servers.splice(removing, 1));
        setRemoving(null);
      }} />}
  </Panel>;
}

function ServerEditor({ server, isNew, onClose, onSave }) {
  function submit(event) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    onSave({
      ...server,
      name: fields.get('name').trim() || 'emby',
      host: fields.get('host').trim(),
      proxy_port: Number(fields.get('proxy_port')),
      public_address: fields.get('public_address').trim(),
      filepath_mapping: fields.get('filepath_mapping'),
      local_filepath: fields.get('local_filepath'),
      direct_path: fields.get('direct_path'),
      library_roots: fields.get('library_roots'),
      portal_admins: fields.get('portal_admins').split('\n').map((name) => name.trim()).filter(Boolean),
      switch: fields.has('switch'),
    });
  }

  return <Modal title={isNew ? '添加服务器' : '编辑服务器'} onClose={onClose}>
    <form onSubmit={submit}>
      <div className="modal-body form-stack">
        <div className="form-grid">
          <Field label="名称"><input name="name" data-initial-focus defaultValue={server.name} /></Field>
          <Field label="上游地址（Emby / Pley）"><input name="host" required defaultValue={server.host} placeholder="http://127.0.0.1:8096" /></Field>
          <Field label="反代端口" hint="客户端通过此端口连接。">
            <input name="proxy_port" type="number" required min={1} max={65535} defaultValue={server.proxy_port} />
          </Field>
          <Field label="公网地址（可选）"><input name="public_address" defaultValue={server.public_address} placeholder="https://media.example.com" /></Field>
        </div>
        <Field label="路径替换" hint="每行一条，格式为 a => b。">
          <textarea name="filepath_mapping" rows={2} defaultValue={server.filepath_mapping} placeholder="/mnt/cloud/115/Media => /Media" />
        </Field>
        <div className="form-grid">
          <Field label="本地路径" hint="命中后由本服务发送文件。"><textarea name="local_filepath" rows={2} defaultValue={server.local_filepath} /></Field>
          <Field label="忽略路径" hint="命中后交给上游。"><textarea name="direct_path" rows={2} defaultValue={server.direct_path} /></Field>
        </div>
        <Field label="strm 库目录" hint="扫描 .strm 文件，按文件名还原路径。">
          <textarea name="library_roots" rows={2} defaultValue={server.library_roots} />
        </Field>
        <Field label="面板管理员用户名" hint="每行填一个媒体服务器用户名，需与该账号的大小写一致。">
          <textarea name="portal_admins" rows={2} spellCheck={false} defaultValue={server.portal_admins?.join('\n')} />
        </Field>
        <Check name="switch" defaultChecked={server.switch}>启用服务器</Check>
      </div>
      <footer><Button onClick={onClose}>取消</Button><Button type="submit" variant="primary">确定</Button></footer>
    </form>
  </Modal>;
}

function Settings({ settings, onEdit }) {
  const server = settings.server;
  const field = (key) => ({
    value: server[key] ?? '',
    onChange: (event) => {
      const value = event.target.value;
      onEdit((next) => { next.server[key] = value; });
    },
  });
  return <div className="settings-stack">
    <Panel title="访问与求片">
      <div className="panel-body form-grid">
        <Field label="本地管理员用户名"><input {...field('admin_username')} spellCheck={false} maxLength={128} /></Field>
        <Field label="本地管理员密码与 API 令牌"><input {...field('admin_token')} type="password" autoComplete="new-password" placeholder="留空保留现有令牌" /></Field>
        <Field label="TMDB API Key 或读取令牌" hint={settings.tmdb_token_set ? '已配置，留空保留现有凭据。' : '填写 API Key 或 API 读取令牌以启用求片。'}>
          <input value={settings.tmdb_token ?? ''} type="password" autoComplete="off" onChange={(event) => {
            const value = event.target.value;
            onEdit((next) => { next.tmdb_token = value; });
          }} />
        </Field>
      </div>
    </Panel>
    <Panel title="缓存与调优">
      <div className="panel-body form-stack">
        <div className="form-grid">
          {numericFields.map(({ key, label, hint, min = 0 }) => <Field label={label} hint={hint} key={key}>
            <input {...field(key)} type="number" min={min} />
          </Field>)}
          <Field label="SQLite 数据文件" hint="保存目录索引、用户绑定、观影记录和求片。">
            <input {...field('file_id_cache_file')} />
          </Field>
        </div>
        <div className="actions checkbox-actions">{Object.entries(toggles).map(([key, label]) => <Check key={key}
          checked={Boolean(server[key])} onChange={(event) => {
            const value = event.target.checked;
            onEdit((next) => { next.server[key] = value; });
          }}>{label}</Check>)}</div>
      </div>
    </Panel>
  </div>;
}

function Drive({ settings, onEdit }) {
  const p115 = settings.p115;
  const rapid = p115.rapid_upload ?? {};
  const update = (key, value, secondary = false) => onEdit((next) => {
    if (secondary) {
      next.p115.rapid_upload ??= {};
      next.p115.rapid_upload[key] = value;
    } else next.p115[key] = value;
  });

  return <div className="settings-stack">
    <div className="split-grid">
      <Panel title="115 主号" actions={<Configured status={p115.cookie_set} />}>
        <div className="panel-body form-stack">
          <Field label="主号 Cookie" hint={p115.cookie_hint || '留空保留当前配置。'}>
            <textarea value={p115.cookie ?? ''} placeholder={cookiePlaceholder} autoComplete="off" spellCheck={false}
              onChange={(event) => update('cookie', event.target.value)} />
          </Field>
          <ConnectionTest account="primary" cookie={p115.cookie} />
          <div className="form-divider" />
          <Field label="接口" hint="用于获取直链。"><select value={p115.api || 'web'} onChange={(event) => update('api', event.target.value)}>
            <option value="web">web（网页版，登录态）</option><option value="app">app（客户端版）</option>
          </select></Field>
          <Field label="接口 User-Agent" hint="换直链时使用，播放器的 User-Agent 逐请求透传。">
            <textarea value={p115.user_agent ?? ''} onChange={(event) => update('user_agent', event.target.value)} />
          </Field>
        </div>
      </Panel>
      <Panel title="共用小号秒传" actions={<Configured status={rapid.cookie_set} />}>
        <div className="panel-body form-stack">
          <Field label="小号 Cookie" hint={rapid.cookie_hint || '留空保留当前配置。'}>
            <textarea value={rapid.cookie ?? ''} placeholder={cookiePlaceholder} autoComplete="off" spellCheck={false}
              onChange={(event) => update('cookie', event.target.value, true)} />
          </Field>
          <Field label="小号目标目录 ID" hint="填 0 使用根目录。">
            <input value={rapid.target_cid ?? '0'} inputMode="numeric" onChange={(event) => update('target_cid', event.target.value, true)} />
          </Field>
          <Check checked={Boolean(rapid.enabled)} onChange={(event) => update('enabled', event.target.checked, true)}>播放时秒传到小号</Check>
          <ConnectionTest account="secondary" cookie={rapid.cookie} />
        </div>
      </Panel>
    </div>
    <UserAccounts servers={settings.emby_servers} onEdit={onEdit} />
  </div>;
}

function Configured({ status }) {
  return <Badge tone={status ? 'success' : 'neutral'}>{status ? '已配置' : '未配置'}</Badge>;
}

function ConnectionTest({ account, cookie, fields }) {
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState(null);

  async function test() {
    setBusy(true);
    setResult(null);
    try {
      const { data } = await adminApi('/api/v1/p115/test', { method: 'POST', body: {
        ...(typeof fields === 'function' ? fields() : fields),
        account, cookie: cookie?.trim() ?? '',
      } });
      const roots = data.roots ?? [];
      setResult(data.ok
        ? { tone: 'success', message: '已连通' + (roots.length ? ' · 根目录 ' + roots.join(' / ') : '') }
        : { tone: 'error', message: data.error || '未能连接 115。' });
    } catch (error) {
      setResult({ tone: 'error', message: error.message });
    } finally {
      setBusy(false);
    }
  }

  return <div className="connection-test">
    <Button onClick={test} disabled={busy}>{busy ? '测试中…' : '测试连通'}</Button>
    <Feedback tone={result?.tone}>{result?.message}</Feedback>
  </div>;
}

function UserAccounts({ servers, onEdit }) {
  const [selected, setSelected] = useState(0);
  const [filter, setFilter] = useState('');
  const [editing, setEditing] = useState(null);
  const [removing, setRemoving] = useState(null);
  const index = servers[selected] ? selected : 0;
  const server = servers[index];
  const items = [
    ...Object.entries(server?.user_115_by_name ?? {}).map(([key, account]) => ({ key, account, legacy: false })),
    ...Object.entries(server?.user_115 ?? {}).map(([key, account]) => ({ key, account, legacy: true })),
  ];
  const privateMode = server?.user_115_by_name != null || server?.user_115 != null;
  const search = filter.trim().toLowerCase();
  const shown = items.filter(({ key, account, legacy }) =>
    !search || (!legacy && key.toLowerCase().includes(search)) || (account.name ?? '').toLowerCase().includes(search));

  function editServer(mutate) {
    onEdit((next) => mutate(next.emby_servers[index]));
  }

  return <Panel title="按用户绑定 115" actions={<>
    <Badge tone={privateMode ? 'info' : 'neutral'}>{privateMode ? items.length + ' 个按用户绑定' : '共用设置'}</Badge>
    <Button icon={Plus} disabled={!server} onClick={() => setEditing({})}>添加用户</Button>
  </>}>
    <div className="panel-body form-grid">
      <Field label="Emby / Pley 服务器">
        <select value={index} disabled={!server} onChange={(event) => setSelected(Number(event.target.value))}>
          {!server && <option value={0}>暂无服务器</option>}
          {servers.map((item, index) => <option value={index} key={index}>{item.name || 'Emby / Pley'} · {item.proxy_port}</option>)}
        </select>
      </Field>
      <Field label="查找用户"><input type="search" value={filter} placeholder="用户名或昵称" onChange={(event) => setFilter(event.target.value)} /></Field>
    </div>
    {shown.length ? <Table label="115 用户绑定" columns={['用户名', '115 账号', '目录 ID', '操作']}>
      {shown.map((item) => <tr key={(item.legacy ? 'legacy:' : 'user:') + item.key}>
        <td>{item.legacy ? item.account.name || '旧绑定' : item.key}{!item.legacy && item.account.name && <small>{item.account.name}</small>}</td>
        <td>{item.account.cookie ? '待保存' : item.account.cookie_hint || '—'}</td><td><code>{item.account.target_cid ?? '0'}</code></td>
        <td><div className="actions"><Button onClick={() => setEditing(item)}>{item.legacy ? '改绑用户名' : '编辑'}</Button>
          <Button variant="ghost" onClick={() => setRemoving(item)}>移除</Button></div></td>
      </tr>)}
    </Table> : <Empty icon={Cloud}>{items.length ? '没有匹配的用户。' : '添加绑定后，播放会使用该用户的 115 账号。'}</Empty>}
    {privateMode && !items.length && <div className="panel-body">
      <Button onClick={() => editServer((server) => {
        server.user_115_by_name = null;
        server.user_115 = null;
      })}>恢复共用设置</Button>
    </div>}
    {editing && <UserEditor editing={editing} server={server} onClose={() => setEditing(null)}
      onSave={(username, account) => {
        editServer((server) => {
          server.user_115_by_name = { ...server.user_115_by_name, [username]: account };
          if (editing.legacy) {
            delete server.user_115[editing.key];
            if (!Object.keys(server.user_115).length) server.user_115 = null;
          }
        });
        setEditing(null);
      }} />}
    {removing && <Confirm title="移除绑定" action="移除" message="移除此用户的 115 绑定？保存并应用后生效。"
      onClose={() => setRemoving(null)} onConfirm={() => {
        editServer((server) => { delete (removing.legacy ? server.user_115 : server.user_115_by_name)[removing.key]; });
        setRemoving(null);
      }} />}
  </Panel>;
}

const normalizeUsername = (name) => name.trim().replace(/[A-Z]/g, (character) => character.toLowerCase());

function UserEditor({ editing, server, onClose, onSave }) {
  const [username, setUsername] = useState(editing.legacy ? '' : editing.key ?? '');
  const [cookie, setCookie] = useState('');
  const [error, setError] = useState('');
  const account = editing.account ?? {};

  function submit(event) {
    event.preventDefault();
    const name = username.trim();
    const fields = new FormData(event.currentTarget);
    const taken = Object.keys(server.user_115_by_name ?? {}).some((key) =>
      (editing.legacy || key !== editing.key) && normalizeUsername(key) === normalizeUsername(name));
    if (!name || /\p{Cc}/u.test(name) || taken) {
      setError(taken ? '该用户名已绑定，请编辑已有记录。' : '填写有效的媒体服务器用户名。');
      return;
    }
    onSave(name, {
      ...account,
      ...(editing.legacy ? { from_legacy_user: editing.key } : {}),
      name: fields.get('name').trim(),
      target_cid: fields.get('target_cid').trim(),
      cookie: cookie.trim() || account.cookie || '',
    });
  }

  function connectionFields() {
    const legacy = editing.legacy ? editing.key : account.from_legacy_user;
    return { ...(legacy ? { user_id: legacy } : { username: username.trim() }), host: server.host, proxy_port: server.proxy_port };
  }

  return <Modal title={editing.legacy ? '改绑用户名' : editing.key ? '编辑用户绑定' : '添加用户绑定'} onClose={onClose} compact>
    <form onSubmit={submit}>
      <div className="modal-body form-stack">
        <Field label="Emby / Pley 登录用户名">
          <input value={username} required maxLength={128} autoComplete="off" spellCheck={false} data-initial-focus
            readOnly={Boolean(editing.key && !editing.legacy)} onChange={(event) => setUsername(event.target.value)} />
        </Field>
        <Field label="昵称（可选）"><input name="name" maxLength={100} defaultValue={account.name} /></Field>
        <Field label="用户的 115 Cookie" hint={account.cookie ? '留空保留本次填写的 Cookie。' : account.cookie_hint}>
          <textarea value={cookie} required={!account.cookie_set && !account.cookie} placeholder={cookiePlaceholder}
            autoComplete="off" spellCheck={false} onChange={(event) => setCookie(event.target.value)} />
        </Field>
        <Field label="目标目录 ID" hint="填 0 使用根目录。">
          <input name="target_cid" required inputMode="numeric" pattern="[0-9]+" defaultValue={account.target_cid ?? '0'} />
        </Field>
        <ConnectionTest account="user" fields={connectionFields} cookie={cookie.trim() || account.cookie} />
        <Feedback>{error}</Feedback>
      </div>
      <footer><Button onClick={onClose}>取消</Button><Button type="submit" variant="primary">确定</Button></footer>
    </form>
  </Modal>;
}
