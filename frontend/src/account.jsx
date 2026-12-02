import { useEffect, useRef, useState } from 'react';
import {
  ChevronRight, Cloud, Folder, FolderOpen, QrCode, Server, ShieldCheck, Unlink, User,
} from 'lucide-react';
import {
  Badge, Button, Confirm, Empty, Feedback, Field, Metric, Modal, PageHeading, Panel,
} from './shared.jsx';

const platforms = {
  网页与电脑: { web: '115 网页版', browser: '115 浏览器', pc: 'PC 通用客户端', windows: 'Windows', mac: 'macOS', linux: 'Linux' },
  手机与平板: { android: 'Android', qandroid: 'Android 平板', ios: 'iPhone', ipad: 'iPad', harmony: '鸿蒙' },
  小程序与电视: { wechatmini: '微信小程序', alipaymini: '支付宝小程序', douyinmini: '抖音小程序', tv: '电视端' },
};

export function Account({ profile, onProfile, load }) {
  const [platform, setPlatform] = useState('web');
  const [qr, setQr] = useState(null);
  const [folders, setFolders] = useState(null);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState(null);
  const stream = useRef(null);
  const timer = useRef(null);
  const folderHeading = useRef(null);
  const account = profile.account;
  const assigned = account?.source === 'assigned';

  useEffect(() => {
    const controller = new AbortController();
    load('/me', { signal: controller.signal }).then(onProfile).catch(() => {});
    return () => {
      controller.abort();
      stream.current?.abort();
      clearTimeout(timer.current);
    };
  }, [load, onProfile]);

  function cancel() {
    stream.current?.abort();
    clearTimeout(timer.current);
    setQr(null);
    setFolders(null);
    setBusy(false);
    setFeedback(null);
  }

  function begin() {
    cancel();
    const controller = new AbortController();
    stream.current = controller;
    return controller.signal;
  }

  function inform(message, tone = 'info') {
    setFeedback({ message, tone });
  }

  async function startQr() {
    const signal = begin();
    setBusy(true);
    inform('正在获取二维码…');
    try {
      const reply = await load('/115/qr?' + new URLSearchParams({ platform }), { method: 'POST', signal });
      if (signal.aborted) return;
      const label = Object.values(platforms).find((items) => items[platform])[platform];
      setQr({ src: 'data:image/png;base64,' + reply.image, label });
      inform('使用 115 App 扫描二维码，并确认「' + label + '」登录。');
      const deadline = Date.now() + reply.expires_in * 1000;
      timer.current = setTimeout(() => pollQr(signal, reply.attempt, deadline), 2300);
    } catch (error) {
      if (!signal.aborted) inform(error.message, 'error');
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  async function pollQr(signal, attempt, deadline) {
    if (signal.aborted) return;
    function expire() {
      setQr(null);
      inform('二维码已过期，请重新获取。', 'error');
    }
    if (Date.now() >= deadline) return expire();
    try {
      const reply = await load('/115/qr/poll?' + new URLSearchParams({ attempt }), { method: 'POST', signal });
      if (signal.aborted) return;
      if (reply.status === 'expired') return expire();
      if (reply.status === 'choose_folder') {
        setQr(null);
        setFolders({});
        return readFolders(signal);
      }
      timer.current = setTimeout(() => pollQr(signal, attempt, deadline), 2300);
    } catch (error) {
      if (signal.aborted) return;
      inform(error.message, 'error');
      if ([409, 429, 502].includes(error.status)) timer.current = setTimeout(() => pollQr(signal, attempt, deadline), 3000);
      else setQr(null);
    }
  }

  async function openFolders() {
    const signal = begin();
    setBusy(true);
    inform('正在打开播放目录…');
    try {
      await load('/115/folders/open', { method: 'POST', signal });
      if (signal.aborted) return;
      setFolders({});
      await readFolders(signal);
    } catch (error) {
      if (!signal.aborted) inform(error.message, 'error');
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  async function readFolders(signal, step) {
    setBusy(true);
    inform('正在读取网盘目录…');
    try {
      const response = await load('/115/folders', step ? {
        method: 'POST', body: { revision: folders.revision, ...step }, signal,
      } : { signal });
      if (signal.aborted) return;
      setFolders(response);
      setFeedback(null);
      if (step) folderHeading.current?.focus();
    } catch (error) {
      if (signal.aborted) return;
      if (error.status === 410) setFolders(null);
      else if (error.status === 409) setFolders({});
      inform(error.message, 'error');
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  async function saveFolder() {
    const { signal } = stream.current;
    setBusy(true);
    inform('正在保存播放目录…');
    try {
      await load('/115/folders/save', { method: 'POST', body: { revision: folders.revision }, signal });
      if (signal.aborted) return;
      setFolders(null);
      onProfile(await load('/me', { signal }));
      inform('已保存播放目录。', 'success');
    } catch (error) {
      if (signal.aborted) return;
      if (error.status === 409) return readFolders(signal);
      if (error.status === 410) setFolders(null);
      inform(error.message, 'error');
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  async function unbind() {
    const signal = begin();
    setBusy(true);
    try {
      await load('/115', { method: 'DELETE', signal });
      if (signal.aborted) return;
      setConfirm(false);
      onProfile(await load('/me', { signal }));
      inform('已解除绑定。', 'success');
    } catch (error) {
      if (!signal.aborted) inform(error.message, 'error');
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  const message = <Feedback tone={feedback?.tone}>{feedback?.message}</Feedback>;
  const folderLabel = account?.folder ? account.folder.split('/').filter(Boolean).pop() || '/' : '未设置';

  return <>
    <PageHeading eyebrow="ME" title="我的" />
    <div className="metric-row metric-row--4">
      <Metric label="账号状态" value="正常" icon={ShieldCheck} tone="sky" />
      <Metric label="绑定状态" value={account ? '已绑定' : '未绑定'} icon={User} tone="sky" />
      <Metric label="媒体来源" value={profile.server || '本地'} icon={Server} tone="sky" />
      <Metric label="播放目录" value={folderLabel} icon={FolderOpen} tone="sky" />
    </div>

    {!folders && !confirm && feedback && <div className="workspace-feedback">{message}</div>}

    <div className="account-grid">
      <Panel title="个人账户" seamless>
        <div className="panel-body">
          <div className="profile-head">
            <span className="avatar avatar--lg" aria-hidden="true">{[...profile.username][0]?.toUpperCase() || 'P'}</span>
            <div>
              <div className="actions">
                <strong style={{ fontSize: 18 }}>{profile.username}</strong>
                <Badge tone="info">正常</Badge>
              </div>
              <div style={{ marginTop: 6 }}>
                <Badge tone="neutral">{profile.role === 'admin' ? '管理员账户' : '个人账户'}</Badge>
              </div>
            </div>
          </div>
          <div className="profile-rows">
            <div className="profile-row">
              <div className="profile-row-left">
                <Server size={17} aria-hidden="true" />
                <div><small>媒体服务器</small><strong>{profile.server || '本地账号'}</strong></div>
              </div>
            </div>
            <div className="profile-row">
              <div className="profile-row-left">
                <ShieldCheck size={17} aria-hidden="true" />
                <div><small>账户权限</small><strong>{profile.role === 'admin' ? '管理员' : '标准用户'}</strong></div>
              </div>
            </div>
            <div className="profile-row">
              <div className="profile-row-left">
                <Cloud size={17} aria-hidden="true" />
                <div><small>115 绑定来源</small><strong>{!account ? '未绑定' : assigned ? '管理员分配' : '个人扫码绑定'}</strong></div>
              </div>
            </div>
          </div>
        </div>
      </Panel>

      <Panel title="115 账号信息" seamless>
        <div className="panel-body">
          <div className="account-subcard">
            <div className="profile-head" style={{ marginBottom: 0 }}>
              <span className="list-icon"><Cloud size={20} aria-hidden="true" /></span>
              <div style={{ flex: 1, minWidth: 0 }}>
                <strong>{profile.username}</strong>
                <small className="muted" style={{ display: 'block' }}>{account ? '115 播放直链已就绪' : '尚未绑定 115 播放账号'}</small>
              </div>
              <Badge tone={account ? 'success' : 'neutral'}>{account ? '已绑定' : '未绑定'}</Badge>
            </div>
            <div className="info-tiles">
              <div className="info-tile">
                <span className="info-tile-label"><Cloud size={14} aria-hidden="true" />绑定状态</span>
                <strong>{account ? '已绑定' : '未绑定'}</strong>
              </div>
              <div className="info-tile">
                <span className="info-tile-label"><ShieldCheck size={14} aria-hidden="true" />分配方式</span>
                <strong>{!account ? '—' : assigned ? '管理员分配' : '自主绑定'}</strong>
              </div>
              <div className="info-tile" style={{ gridColumn: '1 / -1' }}>
                <span className="info-tile-label"><FolderOpen size={14} aria-hidden="true" />当前播放目录</span>
                <strong>{account ? account.folder : '请先在右侧完成 115 扫码绑定'}</strong>
              </div>
            </div>
          </div>
          {qr && <div className="qr-box" style={{ marginTop: 16 }}>
            <img src={qr.src} alt={qr.label + '登录二维码'} width="188" height="188" />
            <Button onClick={cancel}>取消扫码</Button>
          </div>}
        </div>
      </Panel>

      <div className="account-action-stack">
        <div className="action-card">
          <div className="action-card-head">
            <span className="list-icon"><QrCode size={18} aria-hidden="true" /></span>
            <span>{assigned ? '绑定其他 115' : account ? '换绑 / 重新扫码' : '扫码绑定 115'}</span>
          </div>
          <Field label="115 登录端"><select value={platform} disabled={busy} onChange={(event) => {
            setPlatform(event.target.value);
            if (qr) {
              cancel();
              inform('已切换登录端，请重新获取二维码。');
            }
          }}>
            {Object.entries(platforms).map(([group, options]) => <optgroup label={group} key={group}>
              {Object.entries(options).map(([value, label]) => <option value={value} key={value}>{label}</option>)}
            </optgroup>)}
          </select></Field>
          <Button variant={account ? 'default' : 'primary'} icon={QrCode} onClick={startQr} disabled={busy}>
            {assigned ? '绑定其他账号' : account ? '重新扫码绑定' : '获取登录二维码'}
          </Button>
        </div>

        <div className="action-card">
          <div className="action-card-head">
            <span className="list-icon"><FolderOpen size={18} aria-hidden="true" /></span>
            <span>播放目录设置</span>
          </div>
          <Button variant={account ? 'primary' : 'default'} icon={FolderOpen} onClick={openFolders} disabled={!account || busy}>
            选择网盘目录
          </Button>
        </div>

        {account && !assigned && <div className="action-card">
          <div className="action-card-head">
            <span className="list-icon"><Unlink size={18} aria-hidden="true" /></span>
            <span>解除 115 绑定</span>
          </div>
          <Button variant="danger" icon={Unlink} onClick={() => setConfirm(true)} disabled={busy}>解除绑定</Button>
        </div>}
      </div>
    </div>

    {folders && <Modal title="选择播放目录" onClose={cancel} busy={busy}>
      <div className="modal-body form-stack">
        <nav className="folder-path" aria-label="当前目录" ref={folderHeading} tabIndex={-1}>
          {folders.path?.map((name, index) => index === folders.path.length - 1
            ? <strong key={index} aria-current="location">{name}</strong>
            : <span key={index}><Button variant="ghost" disabled={busy}
              onClick={() => readFolders(stream.current.signal, { kind: 'ancestor', index })}>{name}</Button>
              <ChevronRight size={14} aria-hidden="true" /></span>)}
        </nav>
        {message}
        <div className="folder-list" aria-busy={busy}>
          {folders.folders?.length ? folders.folders.map((name, index) => <button type="button" key={index} disabled={busy}
            onClick={() => readFolders(stream.current.signal, { kind: 'child', index })}>
            <Folder size={19} aria-hidden="true" /><span>{name}</span><ChevronRight size={16} aria-hidden="true" />
          </button>) : folders.revision && <Empty>这里没有子目录，可以使用当前目录。</Empty>}
          {!folders.revision && !busy && <Button onClick={() => readFolders(stream.current.signal)}>重试读取目录</Button>}
        </div>
      </div>
      <footer><Button onClick={cancel} disabled={busy}>取消</Button>
        <Button variant="primary" onClick={saveFolder} disabled={busy || !folders.revision}>使用这个目录</Button></footer>
    </Modal>}
    {confirm && <Confirm title="解除绑定" action="解除绑定" busy={busy} onClose={() => { setConfirm(false); setFeedback(null); }} onConfirm={unbind}
      message={<><p>解除此 115 播放账号和已选播放目录的绑定？</p>{message}</>} />}
  </>;
}
