import { useState } from 'react';
import { Plus, Server } from 'lucide-react';
import { adminApi } from './admin-api.js';
import {
  Badge, Button, Check, Confirm, Empty, Feedback, Field, Modal, PageHeading, Panel, ResourceState,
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
      verify_redirect: Boolean(server.verify_redirect),
      rewrite_cors_js: Boolean(server.rewrite_cors_js),
    },
    p115: {
      cookie: p115.cookie?.trim() ?? '',
      user_agent: p115.user_agent?.trim() ?? '',
    },
    emby_servers: settings.emby_servers,
  };
}

const pages = {
  servers: ['SERVERS', '服务器', '管理媒体服务器、反代端口和路径规则。更改在「保存并应用」后生效。'],
  p115: ['CLOUD DRIVE', '115 网盘', '配置提供影片文件的 115 主号。用户在「我的」扫码绑定个人播放账号。'],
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
  const update = (key, value) => onEdit((next) => { next.p115[key] = value; });

  return <div className="split-grid">
    <Panel title="115 主号" actions={<Configured status={p115.cookie_set} />}>
      <div className="panel-body form-stack">
        <Field label="主号 Cookie" hint={p115.cookie_hint || '留空保留当前配置。'}>
          <textarea value={p115.cookie ?? ''} placeholder={cookiePlaceholder} autoComplete="off" spellCheck={false}
            onChange={(event) => update('cookie', event.target.value)} />
        </Field>
        <ConnectionTest cookie={p115.cookie} />
        <div className="form-divider" />
        <Field label="接口 User-Agent" hint="播放器请求没有提供 User-Agent 时使用。">
          <textarea value={p115.user_agent ?? ''} onChange={(event) => update('user_agent', event.target.value)} />
        </Field>
      </div>
    </Panel>
  </div>;
}

function Configured({ status }) {
  return <Badge tone={status ? 'success' : 'neutral'}>{status ? '已配置' : '未配置'}</Badge>;
}

function ConnectionTest({ cookie }) {
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState(null);

  async function test() {
    setBusy(true);
    setResult(null);
    try {
      const { data } = await adminApi('/api/v1/p115/test', { method: 'POST', body: {
        cookie: cookie?.trim() ?? '',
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
