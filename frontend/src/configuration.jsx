import { useEffect, useRef, useState } from 'react';
import { Plus, Server } from 'lucide-react';
import { adminApi } from './admin-api.js';
import { SelectMenu } from './select-menu.jsx';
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
  { key: 'max_cache_entries', label: '直链缓存容量', hint: '限制每台媒体服务器保留的直链条目数。', min: 1 },
  { key: 'mediasources_cache_ttl', label: '播放信息缓存（秒）', hint: '缓存 PlaybackInfo，减少对上游的请求。' },
];
const toggles = {
  verify_redirect: '直链验活',
  rewrite_cors_js: '修补网页播放器 CORS',
};

export function savePayload(settings, canManageCredentials) {
  const { server, p115, guangya } = settings;
  const numbers = Object.fromEntries(numericFields.map(({ key, label, min = 0 }) => {
    const value = Number(server[key] || min);
    if (!Number.isSafeInteger(value) || value < min) throw new Error(label + '需要填写不小于 ' + min + ' 的整数。');
    return [key, value];
  }));
  return {
    tmdb_token: settings.tmdb_token?.trim() ?? '',
    provider: settings.provider || '115',
    server: {
      admin_token: server.admin_token ?? '',
      admin_username: server.admin_username?.trim() ?? '',
      ...(canManageCredentials && {
        geoip_database: server.geoip_database?.trim() ?? '',
        host: server.host.trim(),
        admin_port: Number(server.admin_port),
        trusted_proxies: Array.isArray(server.trusted_proxies)
          ? server.trusted_proxies
          : (server.trusted_proxies ?? '').split(/[\s,]+/).filter(Boolean),
        log_level: server.log_level.trim(),
      }),
      ...numbers,
      verify_redirect: Boolean(server.verify_redirect),
      rewrite_cors_js: Boolean(server.rewrite_cors_js),
    },
    p115: {
      cookie: p115.cookie?.trim() ?? '',
      user_agent: p115.user_agent?.trim() ?? '',
    },
    guangya: {
      refresh_token: guangya?.refresh_token?.trim() ?? '',
      access_token: guangya?.access_token?.trim() ?? '',
      client_id: guangya?.client_id?.trim() ?? '',
      user_agent: guangya?.user_agent?.trim() ?? '',
      api: guangya?.api?.trim() ?? '',
      account_api: guangya?.account_api?.trim() ?? '',
      timeout: Number(guangya?.timeout || 20),
    },
    emby_servers: settings.emby_servers,
    ...(canManageCredentials && settings.media_automation && { media_automation: settings.media_automation }),
  };
}

const pages = {
  servers: ['SERVERS', '服务器', '管理媒体服务器地址、管理 API Key、反代端口和路径规则。'],
  'playback-lines': [null, '播放线路', '发布播放器使用的接入地址。同一台媒体服务器可以添加多个地址。'],
  p115: ['CLOUD DRIVE', '网盘', '115 与光鸭网盘二选一；切换后保存并应用即可生效。'],
  settings: ['SETTINGS', '设置', '管理控制台访问、媒体订阅与缓存参数。'],
};

export function Configuration({ page, settings, resource, onEdit, onNavigate, saving, canManageCredentials, children }) {
  const [eyebrow, title, description] = pages[page];
  return <>
    <PageHeading eyebrow={eyebrow} title={title} description={description} />
    {!settings ? <ResourceState resource={resource} loading="正在读取配置…" /> : <fieldset className="configuration" disabled={saving}>
      {page === 'servers' && <Servers servers={settings.emby_servers} onEdit={onEdit} canManageCredentials={canManageCredentials} />}
      {page === 'playback-lines' && <Lines servers={settings.emby_servers} onEdit={onEdit} onServers={() => onNavigate('servers')} />}
      {page === 'p115' && <Drive settings={settings} onEdit={onEdit} />}
      {page === 'settings' && <Settings settings={settings} onEdit={onEdit} canManageCredentials={canManageCredentials} />}
    </fieldset>}
    {children}
  </>;
}

const serverTypes = [['emby', 'Emby'], ['jellyfin', 'Jellyfin']];
const defaultServer = { name: '', kind: 'emby', host: '', switch: true, strm_link: true };

function serverLines(server) {
  return server.playback_lines ?? (server.legacy_line
    ? [{ name: server.name, address: server.legacy_line, enabled: true }]
    : []);
}

function Servers({ servers, onEdit, canManageCredentials }) {
  const [editing, setEditing] = useState(null);
  const [removing, setRemoving] = useState(null);
  const usedPorts = new Set(servers.filter((server) => server.switch).map((server) => server.proxy_port));
  let nextPort = 8096;
  while (usedPorts.has(nextPort)) nextPort += 1;

  return <Panel title="媒体服务器"
    actions={<Button icon={Plus} onClick={() => setEditing(-1)}>添加服务器</Button>}>
    {servers.length ? <div className="server-grid">{servers.map((server, index) => {
      const retired = server.kind === 'pley';
      const kind = serverTypes.find(([value]) => value === server.kind)?.[1] ?? 'Pley';
      const mappingCount = (server.filepath_mapping ?? '').split('\n').filter(Boolean).length;
      const strmRoot = (server.library_roots ?? '').split('\n').find(Boolean);
      const keyState = server.clear_management_api_key ? '待清除' : server.management_api_key ? '待验证' : server.management_key_set ? '已配置' : '待配置';
      return <article className="server-card" key={index}>
        <header>
          <span className={`status-dot ${server.switch ? 'status-dot--ok' : 'status-dot--muted'}`} aria-hidden="true" />
          <div><h3>{server.name || '未命名'}</h3></div>
          <Badge tone={server.switch ? 'success' : 'neutral'}>{retired ? 'Pley 已停止支持' : server.switch ? '已启用' : '已停用'}</Badge>
        </header>
        <div className="server-route">
          <code>{server.host}</code>
          <span className="muted">→</span>
          <code className="server-port">:{server.proxy_port}</code>
        </div>
        <div className="server-facts">
          <div><span className="muted">类型</span><strong>{kind}</strong></div>
          <div><span className="muted">路径替换</span><strong>{mappingCount} 条</strong></div>
          <div><span className="muted">strm 目录</span><strong title={strmRoot}>{strmRoot || '—'}</strong></div>
          {!retired && <div><span className="muted">发布线路</span><strong>{serverLines(server).filter((line) => line.enabled).length} 条</strong></div>}
          {canManageCredentials && <div><span className="muted">管理 Key</span><strong>{keyState}</strong></div>}
        </div>
        <footer className="actions">
          <Button onClick={() => setEditing(index)}>编辑配置</Button>
          {!retired && <Button variant="ghost" onClick={() => onEdit((next) => { next.emby_servers[index].switch = !server.switch; })}>
            {server.switch ? '停用' : '启用'}
          </Button>}
          <Button variant="ghost" onClick={() => setRemoving(index)}>删除</Button>
        </footer>
      </article>;
    })}</div> : <Empty icon={Server}>还没有服务器。点击「添加服务器」创建配置。</Empty>}
    {editing != null && <ServerEditor server={servers[editing] ?? { ...defaultServer, proxy_port: nextPort }} isNew={editing === -1} canManageCredentials={canManageCredentials} onClose={() => setEditing(null)}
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

function ServerEditor({ server, isNew, canManageCredentials, onClose, onSave }) {
  const [clearKey, setClearKey] = useState(Boolean(server.clear_management_api_key));
  const retired = server.kind === 'pley';
  function submit(event) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const host = fields.get('host').trim().replace(/\/+$/, '');
    const kind = fields.get('kind');
    const sameUpstream = kind === server.kind && host === server.host?.replace(/\/+$/, '');
    const newKey = fields.get('management_api_key')?.trim();
    onSave({
      ...server,
      management_key_set: sameUpstream && server.management_key_set,
      management_api_key: clearKey ? undefined : newKey || (sameUpstream ? server.management_api_key : undefined),
      clear_management_api_key: canManageCredentials && clearKey,
      name: fields.get('name').trim() || serverTypes.find(([value]) => value === kind)?.[1],
      kind,
      host,
      proxy_port: Number(fields.get('proxy_port')),
      filepath_mapping: fields.get('filepath_mapping'),
      local_filepath: fields.get('local_filepath'),
      direct_path: fields.get('direct_path'),
      library_roots: fields.get('library_roots'),
      strm_link: fields.has('strm_link'),
      portal_admins: fields.get('portal_admins').split('\n').map((name) => name.trim()).filter(Boolean),
      switch: fields.has('switch'),
    });
  }

  return <Modal title={isNew ? '添加服务器' : '编辑服务器'} onClose={onClose}>
    <form onSubmit={submit}>
      <div className="modal-body form-stack">
        <div className="form-grid">
          <Field label="服务器类型"><SelectMenu name="kind" aria-label="服务器类型" options={serverTypes}
            defaultValue={retired ? 'emby' : server.kind ?? 'emby'} /></Field>
          <Field label="名称"><input name="name" data-initial-focus defaultValue={retired ? '' : server.name} /></Field>
          <Field label="上游地址" hint="Jellyfin 配置了基础 URL 时，请保留子路径。">
            <input name="host" required defaultValue={retired ? '' : server.host} placeholder="http://127.0.0.1:8096" />
          </Field>
          <Field label="反代端口" hint="前置反代转发到此端口。客户端地址在「播放线路」添加。">
            <input name="proxy_port" type="number" required min={1} max={65535} defaultValue={server.proxy_port} />
          </Field>
        </div>
        {canManageCredentials && <div className="form-stack server-management-key">
          <Field label="上游管理 API Key" hint={server.management_key_set || server.management_api_key
            ? '留空保留现有密钥。保存并应用时验证新密钥。'
            : '填写此服务器签发的密钥，用于用户管理和上游播放会话。'}>
            <input name="management_api_key" type="password" autoComplete="new-password" maxLength={1024}
              placeholder={server.management_key_set || server.management_api_key ? '已配置 · 输入可替换' : ''}
              disabled={clearKey} />
          </Field>
          {(server.management_key_set || server.management_api_key) && <Check checked={clearKey}
            onChange={(event) => setClearKey(event.target.checked)}>保存时清除此服务器的管理 API Key</Check>}
        </div>}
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
        <Check name="strm_link" defaultChecked={server.strm_link !== false}>读取 .strm 里的地址（关闭后只按普通路径处理）</Check>
        <Field label="面板管理员用户名" hint="每行填一个媒体服务器用户名，需与该账号的大小写一致。">
          <textarea name="portal_admins" rows={2} spellCheck={false} defaultValue={server.portal_admins?.join('\n')} />
        </Field>
        <Check name="switch" defaultChecked={server.switch}>启用服务器</Check>
      </div>
      <footer><Button onClick={onClose}>取消</Button><Button type="submit" variant="primary">确定</Button></footer>
    </form>
  </Modal>;
}

function Lines({ servers, onEdit, onServers }) {
  const [editing, setEditing] = useState(null);
  const [removing, setRemoving] = useState(null);
  const targets = servers.map((server, index) => ({ server, index })).filter(({ server }) => server.kind !== 'pley');
  const entries = targets.flatMap(({ server, index }) => serverLines(server).map((line, position) => ({
    server, index, line, position,
  })));

  function updateLines(index, change) {
    onEdit((next) => {
      const server = next.emby_servers[index];
      server.playback_lines = serverLines(server).slice();
      change(server.playback_lines);
    });
  }

  return <Panel title="接入地址" actions={<Button icon={Plus} variant="primary" disabled={!targets.length}
    onClick={() => setEditing({ index: targets.find(({ server }) => server.switch)?.index ?? targets[0].index })}>添加线路</Button>}>
    {!targets.length ? <Empty icon={Server}>
      <p>先添加 Emby 或 Jellyfin 服务器，再为它发布接入地址。</p>
      <Button onClick={onServers}>前往服务器</Button>
    </Empty> : !entries.length ? <Empty icon={Server}>暂无播放线路。添加前置反代分配的地址后，用户即可在播放线路页看到它。</Empty>
      : <div className="line-list">{entries.map(({ server, index, line, position }) => <article className="line-card" key={`${index}:${position}`}>
        <div className="line-card-head">
          <div>
            <h2>{line.name}</h2>
            <small className="muted">{server.name} · :{server.proxy_port}</small>
          </div>
          <Badge tone={line.enabled && server.switch ? 'success' : 'neutral'}>
            {!server.switch ? '服务器已停用' : line.enabled ? '公开' : '已隐藏'}
          </Badge>
        </div>
        <div className="line-card-controls">
          <input className="connection-address" value={line.address} readOnly aria-label={`${line.name}接入地址`} />
          <div className="actions">
            <Button onClick={() => setEditing({ index, position, line })}>编辑</Button>
            <Button variant="ghost" onClick={() => updateLines(index, (lines) => {
              lines[position] = { ...line, enabled: !line.enabled };
            })}>{line.enabled ? '隐藏' : '公开'}</Button>
            <Button variant="ghost" onClick={() => setRemoving({ index, position, line })}>删除</Button>
          </div>
        </div>
      </article>)}</div>}
    {editing && <LineEditor entry={editing} targets={targets} onClose={() => setEditing(null)} onSave={(index, line) => {
      onEdit((next) => {
        const server = next.emby_servers[index];
        const lines = serverLines(server).slice();
        if (editing.line && editing.index === index) {
          lines[editing.position] = line;
        } else {
          lines.push(line);
          if (editing.line) {
            const previous = next.emby_servers[editing.index];
            previous.playback_lines = serverLines(previous).filter((_, position) => position !== editing.position);
          }
        }
        server.playback_lines = lines;
      });
      setEditing(null);
    }} />}
    {removing && <Confirm title="删除播放线路" action="删除" message={`保存并应用后，用户将看不到「${removing.line.name}」。`}
      onClose={() => setRemoving(null)} onConfirm={() => {
        updateLines(removing.index, (lines) => { lines.splice(removing.position, 1); });
        setRemoving(null);
      }} />}
  </Panel>;
}

function LineEditor({ entry, targets, onClose, onSave }) {
  const [error, setError] = useState('');
  function submit(event) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const name = fields.get('name').trim();
    try {
      const url = new URL(fields.get('address').trim());
      if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password || url.search || url.hash || !name) {
        throw new Error();
      }
      onSave(Number(fields.get('server')), { name, address: url.href, enabled: fields.has('enabled') });
    } catch {
      setError('请填写线路名称和无凭据、查询参数或片段的 HTTP(S) 接入地址。');
    }
  }

  return <Modal title={entry.line ? '编辑线路' : '添加线路'} onClose={onClose}>
    <form onSubmit={submit}>
      <div className="modal-body form-stack">
        <Field label="媒体服务器"><SelectMenu name="server" aria-label="媒体服务器"
          defaultValue={String(entry.index)} options={targets.map(({ index, server }) =>
            [String(index), `${server.name} · :${server.proxy_port}${server.switch ? '' : '（已停用）'}`])} /></Field>
        <Field label="线路名称"><input name="name" required maxLength={80} defaultValue={entry.line?.name} data-initial-focus /></Field>
        <Field label="接入地址" hint="填播放器使用的完整地址。前置反代需要转发到上面选中的端口。">
          <input name="address" type="url" required defaultValue={entry.line?.address} placeholder="https://media.example.com/jellyfin" />
        </Field>
        <Check name="enabled" defaultChecked={entry.line?.enabled ?? true}>向用户公开</Check>
        <Feedback tone="error">{error}</Feedback>
      </div>
      <footer><Button onClick={onClose}>取消</Button><Button type="submit" variant="primary">确定</Button></footer>
    </form>
  </Modal>;
}

function Settings({ settings, onEdit, canManageCredentials }) {
  const [apiToken, setApiToken] = useState('');
  const [tokenError, setTokenError] = useState('');
  const [tokenSaved, setTokenSaved] = useState(false);
  const [rotating, setRotating] = useState(false);
  const [confirmRotate, setConfirmRotate] = useState(false);
  const server = settings.server;
  const automation = settings.media_automation ?? {};
  const setAutomation = (key, value) => onEdit((next) => {
    next.media_automation = { ...next.media_automation, [key]: value };
  });
  const field = (key) => ({
    value: server[key] ?? '',
    onChange: (event) => {
      const value = event.target.value;
      onEdit((next) => { next.server[key] = value; });
    },
  });
  async function rotateApiToken() {
    setConfirmRotate(false);
    setRotating(true);
    setTokenError('');
    try {
      const { data } = await adminApi('/api/v1/settings/api-token', { method: 'POST' });
      setApiToken(data.token);
      setTokenSaved(true);
    } catch (error) {
      setTokenError(error.message);
    } finally {
      setRotating(false);
    }
  }
  return <div className="settings-sections">
    <section className="settings-row">
      <div className="settings-row-info">
        <h2>访问与求片</h2>
        <p className="muted">配置本地管理员登录凭据与 TMDB 片库元数据密钥。</p>
      </div>
      <div className="panel"><div className="panel-body form-grid">
        <Field label="本地管理员用户名"><input {...field('admin_username')} spellCheck={false} maxLength={128} /></Field>
        <Field label="本地管理员密码"><input {...field('admin_token')} type="password" autoComplete="new-password" placeholder="留空保留现有密码" /></Field>
        <Field label="TMDB API Key 或读取令牌" className="field--full" hint={settings.tmdb_token_set ? '已配置，留空保留现有凭据。' : '填写 API Key 或 API 读取令牌以启用求片。'}>
          <input value={settings.tmdb_token ?? ''} type="password" autoComplete="off" onChange={(event) => {
            const value = event.target.value;
            onEdit((next) => { next.tmdb_token = value; });
          }} />
        </Field>
      </div></div>
    </section>

    {canManageCredentials && <section className="settings-row">
      <div className="settings-row-info">
        <h2>管理 API 令牌</h2>
        <p className="muted">脚本通过 Authorization: Bearer 使用此令牌。</p>
      </div>
      <div className="panel"><div className="panel-body form-stack">
        <div className="actions">
          <Button variant="secondary" disabled={rotating} onClick={() => setConfirmRotate(true)}>
            {server.admin_api_token_set || tokenSaved ? '轮换令牌' : '生成令牌'}
          </Button>
        </div>
        {confirmRotate && <div className="actions">
          <span>生成后，旧 API 令牌立即失效。</span>
          <Button variant="primary" onClick={rotateApiToken}>确认生成</Button>
          <Button variant="ghost" onClick={() => setConfirmRotate(false)}>取消</Button>
        </div>}
        {tokenError && <Feedback tone="error">{tokenError}</Feedback>}
        {apiToken && <Field label="新令牌" hint="请立即复制并保存。离开此页后将无法再次查看。">
          <input value={apiToken} readOnly onFocus={(event) => event.currentTarget.select()} />
        </Field>}
      </div></div>
    </section>}

    {canManageCredentials && <section className="settings-row">
      <div className="settings-row-info">
        <h2>监听与反代</h2>
        <p className="muted">管理后台的监听地址、端口和终端日志级别在服务重启后生效。</p>
      </div>
      <div className="panel"><div className="panel-body form-grid">
        <Field label="监听地址"><input {...field('host')} spellCheck={false} placeholder="0.0.0.0" /></Field>
        <Field label="管理端口"><input {...field('admin_port')} type="number" min={1} max={65535} /></Field>
        <Field label="可信前置反代 IP" className="field--full" hint="每行填写一个反代连接映渡所用的 IP。用于识别公网域名、子路径和客户端 IP。">
          <textarea {...field('trusted_proxies')} rows={3}
            value={Array.isArray(server.trusted_proxies) ? server.trusted_proxies.join('\n') : server.trusted_proxies ?? ''}
            spellCheck={false} />
        </Field>
        <Field label="终端日志级别" hint="已设置 RUST_LOG 时，以环境变量为准。"><input {...field('log_level')} spellCheck={false} placeholder="info" /></Field>
      </div></div>
    </section>}

    {canManageCredentials && <section className="settings-row">
      <div className="settings-row-info">
        <h2>MoviePilot 自动化</h2>
        <p className="muted">对接 MoviePilot v3，处理审批通过的求片并提供下载进度。</p>
      </div>
      <div className="panel"><div className="panel-body form-stack">
        <div className="form-grid">
          <Field label="MoviePilot v3 地址" hint="填写映渡可访问的 MoviePilot 地址。">
            <input type="url" placeholder="http://192.168.1.10:3000" value={automation.moviepilot_url ?? ''}
              onChange={(event) => setAutomation('moviepilot_url', event.target.value)} />
          </Field>
          <Field label="MoviePilot API Key" hint={automation.moviepilot_key_set ? '留空保留密钥，更换地址时请重新填写。' : '填写 MoviePilot 的 API_TOKEN。'}>
            <input type="password" autoComplete="new-password" value={automation.moviepilot_key ?? ''}
              onChange={(event) => setAutomation('moviepilot_key', event.target.value)} />
          </Field>
        </div>
      </div></div>
    </section>}

    {canManageCredentials && <section className="settings-row">
      <div className="settings-row-info">
        <h2>播放地区</h2>
        <p className="muted">本地解析播放 IP 所属国家与地区，用于实时播放与地区热力图。</p>
      </div>
      <div className="panel"><div className="panel-body">
        <Field label="GeoIP 数据库路径" hint="填写服务器上 City 或 Country .mmdb 文件的路径，地区完全在本机查询。">
          <input {...field('geoip_database')} placeholder="/data/geoip.mmdb" spellCheck={false} />
        </Field>
      </div></div>
    </section>}

    <section className="settings-row">
      <div className="settings-row-info">
        <h2>缓存与调优</h2>
        <p className="muted">控制 302 直链复用窗口、目录索引过期、本地 SQLite 存储与兼容开关。</p>
      </div>
      <div className="panel"><div className="panel-body form-stack">
        <div className="form-grid">
          {numericFields.map(({ key, label, hint, min = 0 }) => <Field label={label} hint={hint} key={key}>
            <input {...field(key)} type="number" min={min} />
          </Field>)}
          {canManageCredentials && <Field label="SQLite 数据文件" className="field--full"
            hint="保存站点设置和用户数据。部署环境通过 YINGDU_DATABASE 指定路径。">
            <input value={server.file_id_cache_file} readOnly />
          </Field>}
        </div>
        <div className="form-divider" />
        <div className="actions checkbox-actions">{Object.entries(toggles).map(([key, label]) => <Check key={key}
          checked={Boolean(server[key])} onChange={(event) => {
            const value = event.target.checked;
            onEdit((next) => { next.server[key] = value; });
          }}>{label}</Check>)}</div>
      </div></div>
    </section>
  </div>;
}

function Drive({ settings, onEdit }) {
  const p115 = settings.p115;
  const guangya = settings.guangya ?? {};
  const provider = settings.provider || '115';
  const update = (key, value) => onEdit((next) => { next.p115[key] = value; });

  return <div className="settings-stack">
    <Panel title="网盘来源">
      <div className="panel-body form-stack">
        <Field label="同一时间启用的网盘" hint="切换来源会重建该网盘的目录索引，另一份配置会保留。">
          <SelectMenu aria-label="网盘来源" options={[['115', '115 网盘'], ['guangya', '光鸭网盘']]}
            value={provider} onChange={(value) => onEdit((next) => { next.provider = value; })} />
        </Field>
        <Feedback tone="info">
          {'网盘来源只由管理员在这里切换，用户端不能自行选择。' + (provider === '115'
            ? '当前使用 115：用户在「我的账户」扫码绑定个人 115 账号后，播放走各自网盘直链。'
            : '当前使用光鸭：主号只负责检索目录；用户在「我的账户」扫码绑定自己的光鸭号后，播放时会从主号秒传到用户目录再取直链。')}
        </Feedback>
      </div>
    </Panel>
    {provider === '115' ? <div className="drive-layout">
      <Panel title="主号凭据" actions={<Configured status={p115.cookie_set} />}>
        <div className="panel-body form-stack">
          <Field label="主号 Cookie" hint={p115.cookie_hint || '留空保留当前配置。保存并应用后生效。'}>
            <textarea rows={4} value={p115.cookie ?? ''} placeholder={cookiePlaceholder} autoComplete="off" spellCheck={false}
              onChange={(event) => update('cookie', event.target.value)} />
          </Field>
          <ConnectionTest cookie={p115.cookie} />
        </div>
      </Panel>
      <Panel title="请求标识与说明">
        <div className="panel-body form-stack">
          <Field label="默认接口 User-Agent" hint="当播放器请求未携带 User-Agent 时使用此标识向 115 换取直链。">
            <textarea rows={3} value={p115.user_agent ?? ''} onChange={(event) => update('user_agent', event.target.value)} />
          </Field>
          <div className="form-divider" />
          <p className="muted" style={{ fontSize: 13 }}>
            主号用于服务端检索目录与解析影片文件 ID；普通用户在「用户面板 → 我的账户」中扫码绑定个人 115 账号后，播放流量将走各自网盘直链。
          </p>
        </div>
      </Panel>
    </div> : <GuangyaSettings guangya={guangya} onEdit={onEdit} />}
  </div>;
}

function GuangyaSettings({ guangya, onEdit }) {
  const update = (key, value) => onEdit((next) => {
    next.guangya ??= {};
    next.guangya[key] = value;
  });

  return <div className="settings-stack">
    <div className="split-grid">
      <Panel title="光鸭主号" actions={<Configured status={guangya.token_set} />}>
        <div className="panel-body form-stack">
          <Field label="刷新令牌（refresh_token）" hint={guangya.token_hint || '留空保留当前配置。'}>
            <textarea value={guangya.refresh_token ?? ''} autoComplete="off" spellCheck={false} rows={3}
              placeholder="从光鸭登录态中取得 refresh_token"
              onChange={(event) => update('refresh_token', event.target.value)} />
          </Field>
          <Field label="访问令牌（access_token，可选）" hint={guangya.access_token_hint || '通常留空，服务会用刷新令牌自动换取。'}>
            <textarea value={guangya.access_token ?? ''} autoComplete="off" spellCheck={false} rows={2}
              onChange={(event) => update('access_token', event.target.value)} />
          </Field>
          <GuangyaConnectionTest guangya={guangya} />
        </div>
      </Panel>
      <Panel title="接口">
        <div className="panel-body form-stack">
          <Field label="Client ID" hint="光鸭开放接口使用的客户端标识。">
            <input value={guangya.client_id ?? ''} spellCheck={false} onChange={(event) => update('client_id', event.target.value)} />
          </Field>
          <Field label="API 地址">
            <input value={guangya.api ?? ''} spellCheck={false} onChange={(event) => update('api', event.target.value)} />
          </Field>
          <Field label="账号 API 地址" hint="用于刷新 access_token。">
            <input value={guangya.account_api ?? ''} spellCheck={false} onChange={(event) => update('account_api', event.target.value)} />
          </Field>
          <Field label="接口 User-Agent">
            <textarea value={guangya.user_agent ?? ''} rows={2} onChange={(event) => update('user_agent', event.target.value)} />
          </Field>
          <Field label="请求超时（秒）">
            <input type="number" min={1} value={guangya.timeout ?? 20}
              onChange={(event) => update('timeout', Number(event.target.value))} />
          </Field>
        </div>
      </Panel>
    </div>
    <Panel title="主号登录" actions={<Badge tone="info">管理员</Badge>}>
      <div className="panel-body form-stack">
        <p className="muted" style={{ fontSize: 13 }}>
          扫码或使用手机号验证码登录光鸭主号。登录成功后令牌会填入上方表单，点击「保存并应用」后生效。
        </p>
        <GuangyaAccountLogin onEdit={onEdit} />
      </div>
    </Panel>
    <Feedback>
      路径替换与 115 相同：把媒体库路径映射到光鸭中的目录。切换网盘后旧索引会自动清空并重建。
      普通用户在「用户面板 → 我的账户」扫码绑定自己的光鸭号并选择接收目录；未绑定时仍由主号直接播放。
    </Feedback>
  </div>;
}

function GuangyaAccountLogin({ onEdit }) {
  const [mode, setMode] = useState('qr');
  const [phone, setPhone] = useState('');
  const [code, setCode] = useState('');
  const [challenge, setChallenge] = useState(null);
  const [cooldown, setCooldown] = useState(0);
  const [qr, setQr] = useState(null);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState(null);
  const poll = useRef(null);
  const polling = useRef(false);

  useEffect(() => () => stopQr(), []);
  useEffect(() => {
    if (!cooldown) return undefined;
    const timer = setTimeout(() => setCooldown((value) => value - 1), 1000);
    return () => clearTimeout(timer);
  }, [cooldown]);

  function stopQr() {
    clearInterval(poll.current);
    poll.current = null;
  }

  function switchMode(next) {
    if (next === mode) return;
    stopQr();
    setQr(null);
    setFeedback(null);
    setMode(next);
  }

  function applyTokens(data) {
    if (!data.access_token || !data.refresh_token) {
      setFeedback({ tone: 'error', message: '光鸭没有返回完整令牌，请重新登录。' });
      return;
    }
    onEdit((next) => {
      next.guangya ??= {};
      next.guangya.access_token = data.access_token;
      next.guangya.refresh_token = data.refresh_token;
    });
    stopQr();
    setQr(null);
    setChallenge(null);
    setCode('');
    setFeedback({ tone: 'success', message: '已获取光鸭主号令牌，点击「保存并应用」后生效。' });
  }

  async function startQr() {
    stopQr();
    setBusy(true);
    setFeedback({ tone: 'info', message: '正在获取光鸭登录二维码…' });
    try {
      const { data } = await adminApi('/api/v1/guangya/qr', { method: 'POST', body: {} });
      setQr(data);
      setFeedback({ tone: 'info', message: '使用光鸭 App 扫描二维码，并在手机上确认登录。' });
      const delay = Math.max(2, Number(data.interval) || 5) * 1000;
      poll.current = setInterval(() => pollQr(data.device_code), delay);
    } catch (error) {
      setFeedback({ tone: 'error', message: error.message });
    } finally {
      setBusy(false);
    }
  }

  async function pollQr(deviceCode) {
    if (polling.current) return;
    polling.current = true;
    try {
      const { data } = await adminApi('/api/v1/guangya/qr/poll?device_code=' + encodeURIComponent(deviceCode));
      if (data.status === 'pending') return;
      stopQr();
      if (data.status === 'ready') {
        applyTokens(data);
      } else {
        setQr(null);
        setFeedback({ tone: 'error', message: data.message || '二维码已过期，请重新获取。' });
      }
    } catch (error) {
      stopQr();
      setQr(null);
      setFeedback({ tone: 'error', message: error.message });
    } finally {
      polling.current = false;
    }
  }

  async function sendSms() {
    setBusy(true);
    setFeedback({ tone: 'info', message: '正在发送短信验证码…' });
    try {
      const { data } = await adminApi('/api/v1/guangya/sms', { method: 'POST', body: { phone } });
      setChallenge(data);
      setCooldown(60);
      setFeedback({ tone: 'success', message: '验证码已发送，请查看手机短信。' });
    } catch (error) {
      setFeedback({ tone: 'error', message: error.message });
    } finally {
      setBusy(false);
    }
  }

  async function loginWithSms() {
    if (!challenge?.verification_id) {
      setFeedback({ tone: 'error', message: '请先获取短信验证码。' });
      return;
    }
    setBusy(true);
    setFeedback({ tone: 'info', message: '正在验证手机号…' });
    try {
      const { data } = await adminApi('/api/v1/guangya/sms/login', {
        method: 'POST',
        body: { phone, verification_id: challenge.verification_id, code },
      });
      applyTokens(data);
    } catch (error) {
      setFeedback({ tone: 'error', message: error.message });
    } finally {
      setBusy(false);
    }
  }

  return <div className="form-stack">
    <div className="actions">
      <Button variant={mode === 'qr' ? 'primary' : 'ghost'} onClick={() => switchMode('qr')} disabled={busy}>扫码登录</Button>
      <Button variant={mode === 'phone' ? 'primary' : 'ghost'} onClick={() => switchMode('phone')} disabled={busy}>手机号登录</Button>
    </div>
    {mode === 'qr' ? <>
      <div className="actions">
        <Button variant="primary" onClick={startQr} disabled={busy}>{busy ? '正在获取…' : '获取登录二维码'}</Button>
      </div>
      {qr && <div className="qr-box">
        <img src={qr.image} alt="光鸭主号登录二维码" width="180" height="180" />
        {qr.user_code && <p className="muted">确认码：<strong>{qr.user_code}</strong></p>}
        <Button variant="ghost" onClick={() => { stopQr(); setQr(null); setFeedback(null); }}>取消扫码</Button>
      </div>}
    </> : <>
      <div className="account-bind-form">
        <Field label="手机号">
          <input value={phone} inputMode="tel" autoComplete="tel" placeholder="+86 13800000000" disabled={busy}
            onChange={(event) => setPhone(event.target.value)} />
        </Field>
        <Button variant={challenge ? 'default' : 'primary'} onClick={sendSms} disabled={busy || !phone.trim() || cooldown > 0}>
          {cooldown > 0 ? cooldown + 's 后可重发' : challenge ? '重新发送验证码' : '发送验证码'}
        </Button>
      </div>
      {challenge && <div className="account-bind-form" style={{ marginTop: 12 }}>
        <Field label="短信验证码">
          <input value={code} inputMode="numeric" autoComplete="one-time-code" maxLength={8} placeholder="请输入验证码"
            disabled={busy} onChange={(event) => setCode(event.target.value.replace(/\D/g, ''))} />
        </Field>
        <Button variant="primary" onClick={loginWithSms} disabled={busy || !code}>验证并登录</Button>
      </div>}
    </>}
    <Feedback tone={feedback?.tone}>{feedback?.message}</Feedback>
  </div>;
}

function GuangyaConnectionTest({ guangya }) {
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState(null);

  async function test() {
    setBusy(true);
    setResult(null);
    try {
      const { data } = await adminApi('/api/v1/guangya/test', { method: 'POST', body: {
        refresh_token: guangya["refresh_token"]?.trim?.() ?? '',
        access_token: guangya.access_token?.trim() ?? '',
      } });
      const roots = data.roots ?? [];
      setResult(data.ok
        ? { tone: 'success', message: '已连通' + (roots.length ? ' · 根目录 ' + roots.join(' / ') : '') }
        : { tone: 'error', message: data.error || '未能连接光鸭。' });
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
