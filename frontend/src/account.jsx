import { SelectMenu } from './select-menu.jsx';
import { useEffect, useRef, useState } from 'react';
import {
  ChevronRight, Cloud, Folder, FolderOpen, QrCode, Server, ShieldCheck, Unlink,
} from 'lucide-react';
import {
  Badge, Button, Confirm, Empty, Feedback, Field, Modal, PageHeading, Panel,
} from './shared.jsx';

const platforms = {
  网页与电脑: { web: '115 网页版', browser: '115 浏览器', pc: 'PC 通用客户端', windows: 'Windows', mac: 'macOS', linux: 'Linux' },
  手机与平板: { android: 'Android', qandroid: 'Android 平板', ios: 'iPhone', ipad: 'iPad', harmony: '鸿蒙' },
  小程序与电视: { wechatmini: '微信小程序', alipaymini: '支付宝小程序', douyinmini: '抖音小程序', tv: '电视端' },
};

export function Account({ profile, onProfile, load }) {
  const guangya = profile.provider === 'guangya';
  const driveName = guangya ? '光鸭' : '115';
  const prefix = guangya ? '/guangya' : '/115';
  const [platform, setPlatform] = useState('web');
  const [loginMode, setLoginMode] = useState('qr');
  const [phone, setPhone] = useState('');
  const [code, setCode] = useState('');
  const [sms, setSms] = useState(null);
  const [smsCooldown, setSmsCooldown] = useState(0);
  const [qr, setQr] = useState(null);
  const [folders, setFolders] = useState(null);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState(null);
  const stream = useRef(null);
  const timer = useRef(null);
  const smsTimer = useRef(null);
  const folderHeading = useRef(null);
  const account = profile.account;

  useEffect(() => {
    const controller = new AbortController();
    load('/me', { signal: controller.signal }).then(onProfile).catch(() => {});
    return () => {
      controller.abort();
      stream.current?.abort();
      clearTimeout(timer.current);
      clearInterval(smsTimer.current);
    };
  }, [load, onProfile]);

  function resetQr() {
    stream.current?.abort();
    clearTimeout(timer.current);
    setQr(null);
    setFolders(null);
    setFeedback(null);
  }

  function cancel() {
    resetQr();
    clearInterval(smsTimer.current);
    setSms(null);
    setSmsCooldown(0);
    setCode('');
    setBusy(false);
  }

  function begin(keepSms = false) {
    if (keepSms) {
      resetQr();
    } else {
      cancel();
    }
    const controller = new AbortController();
    stream.current = controller;
    return controller.signal;
  }

  function inform(message, tone = 'info') {
    setFeedback({ message, tone });
  }

  function switchMode(mode) {
    if (mode === loginMode) return;
    cancel();
    setLoginMode(mode);
  }

  function startCooldown(seconds) {
    clearInterval(smsTimer.current);
    setSmsCooldown(seconds);
    smsTimer.current = setInterval(() => {
      setSmsCooldown((value) => {
        if (value <= 1) {
          clearInterval(smsTimer.current);
          return 0;
        }
        return value - 1;
      });
    }, 1000);
  }

  async function sendSms() {
    const signal = begin(true);
    setBusy(true);
    inform('正在发送短信验证码…');
    try {
      const reply = await load('/guangya/sms', { method: 'POST', body: { phone }, signal });
      if (signal.aborted) return;
      setSms({ attempt: reply.attempt });
      startCooldown(60);
      inform('验证码已发送，请查看手机短信。', 'success');
    } catch (error) {
      if (!signal.aborted) inform(error.message, 'error');
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  async function loginWithSms() {
    if (!sms?.attempt) return inform('请先获取短信验证码', 'error');
    const signal = begin(true);
    setBusy(true);
    inform('正在验证手机号…');
    try {
      const reply = await load('/guangya/sms/login', {
        method: 'POST', body: { attempt: sms.attempt, code }, signal,
      });
      if (signal.aborted) return;
      if (reply.status === 'choose_folder') {
        setSms(null);
        setCode('');
        setFolders({});
        return readFolders(signal);
      }
      inform('登录没有完成，请重新获取验证码。', 'error');
    } catch (error) {
      if (!signal.aborted) inform(error.message, 'error');
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  async function startQr() {
    const signal = begin();
    setBusy(true);
    inform('正在获取二维码…');
    try {
      const reply = guangya
        ? await load('/guangya/qr', { method: 'POST', signal })
        : await load('/115/qr?' + new URLSearchParams({ platform }), { method: 'POST', signal });
      if (signal.aborted) return;
      const label = guangya ? '光鸭' : Object.values(platforms).find((items) => items[platform])[platform];
      setQr({ src: guangya ? reply.image : 'data:image/png;base64,' + reply.image, label, code: reply.user_code });
      inform(guangya ? '使用光鸭 App 扫描二维码，并在手机上确认登录。'
        : '使用 115 App 扫描二维码，并确认「' + label + '」登录。');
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
      const reply = await load(prefix + '/qr/poll?' + new URLSearchParams({ attempt }), { method: 'POST', signal });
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
      await load(prefix + '/folders/open', { method: 'POST', signal });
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
      const response = await load(prefix + '/folders', step ? {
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
      await load(prefix + '/folders/save', { method: 'POST', body: { revision: folders.revision }, signal });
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
      await load(prefix, { method: 'DELETE', signal });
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
    <PageHeading eyebrow="ACCOUNT" title="我的账户"
      description={'管理个人账号信息与 ' + driveName + ' 网盘播放目录绑定。'} />

    {!folders && !confirm && feedback && <div className="workspace-feedback">{message}</div>}

    <div className="account-layout">
      <section className="panel account-profile-card">
        <div className="panel-body">
          <div className="profile-head">
            <span className="avatar avatar--lg" aria-hidden="true">{[...profile.username][0]?.toUpperCase() || 'P'}</span>
            <div className="profile-identity">
              <h2>{profile.username}</h2>
              <div className="actions">
                <Badge tone="info">{profile.role === 'admin' ? '管理员' : '标准用户'}</Badge>
                <Badge tone={account ? 'success' : 'neutral'}>{account ? driveName + ' 已绑定' : '未绑定 ' + driveName}</Badge>
              </div>
            </div>
          </div>
          <dl className="kv-list">
            <div><dt><Server size={14} aria-hidden="true" />媒体服务器</dt><dd>{profile.server || '本地账号'}</dd></div>
            <div><dt><ShieldCheck size={14} aria-hidden="true" />账号状态</dt><dd>正常</dd></div>
            <div><dt><Cloud size={14} aria-hidden="true" />绑定方式</dt><dd>{account ? '个人扫码绑定' : '未绑定'}</dd></div>
            <div><dt><FolderOpen size={14} aria-hidden="true" />播放目录</dt><dd title={account?.folder}>{folderLabel}</dd></div>
          </dl>
        </div>
      </section>

      <Panel title={driveName + ' 播放账号'} actions={<Badge tone={account ? 'success' : 'warning'}>{account ? '已就绪' : '待绑定'}</Badge>}>
        <div className="panel-body account-drive-body">
          <div className="account-drive-row">
            <div>
              <span className="muted">当前播放目录</span>
              <p className="account-folder-value">{account ? account.folder : '尚未绑定 ' + driveName + ' 播放账号，请在下方扫码完成绑定。'}</p>
            </div>
            <div className="actions">
              <Button variant={account ? 'primary' : 'default'} icon={FolderOpen} onClick={openFolders} disabled={!account || busy}>
                选择网盘目录
              </Button>
              {account && <Button variant="danger" icon={Unlink} onClick={() => setConfirm(true)} disabled={busy}>解除绑定</Button>}
            </div>
          </div>

          <div className="form-divider" />

          <div className="account-bind-section">
            {guangya && <div className="actions" style={{ marginBottom: 12 }}>
              <Button variant={loginMode === 'qr' ? 'primary' : 'ghost'} onClick={() => switchMode('qr')} disabled={busy}>扫码登录</Button>
              <Button variant={loginMode === 'phone' ? 'primary' : 'ghost'} onClick={() => switchMode('phone')} disabled={busy}>手机号登录</Button>
            </div>}

            {(!guangya || loginMode === 'qr') && <>
              <div className="account-bind-controls">
                <div>
                  <h3>{account ? '换绑 / 重新扫码' : '扫码绑定 ' + driveName}</h3>
                  <p className="muted">{guangya
                    ? '生成光鸭登录二维码，用光鸭 App 扫码确认后选择接收转存文件的目录。'
                    : '选择对应的 115 登录端，生成二维码后使用 115 App 扫码确认。'}</p>
                </div>
                <div className="account-bind-form">
                  {!guangya && <Field label="115 登录端"><SelectMenu value={platform} groups={platforms} disabled={busy} onChange={(value) => {
                      if (value === platform) return;
                      setPlatform(value);
                      if (qr) {
                        cancel();
                        inform('已切换登录端，请重新获取二维码。');
                      }
                    }} /></Field>}
                  <Button variant={account ? 'default' : 'primary'} icon={QrCode} onClick={startQr} disabled={busy}>
                    {account ? '重新扫码绑定' : '获取登录二维码'}
                  </Button>
                </div>
              </div>
              {qr && <div className="qr-box">
                <img src={qr.src} alt={qr.label + '登录二维码'} width="180" height="180" />
                {qr.code && <p className="muted">确认码：<strong>{qr.code}</strong></p>}
                <Button variant="ghost" onClick={cancel}>取消扫码</Button>
              </div>}
            </>}

            {guangya && loginMode === 'phone' && <>
              <div className="account-bind-controls">
                <div>
                  <h3>{account ? '换绑 / 手机号登录' : '手机号登录光鸭'}</h3>
                  <p className="muted">输入手机号获取短信验证码，验证后选择接收转存文件的目录。</p>
                </div>
                <div className="account-bind-form">
                  <Field label="手机号"><input value={phone} inputMode="tel" autoComplete="tel"
                    placeholder="+86 13800000000" disabled={busy}
                    onChange={(event) => setPhone(event.target.value)} /></Field>
                  <Button variant={sms?.attempt ? 'default' : 'primary'} onClick={sendSms}
                    disabled={busy || !phone.trim() || smsCooldown > 0}>
                    {smsCooldown > 0 ? smsCooldown + 's 后可重发' : sms?.attempt ? '重新发送验证码' : '发送验证码'}
                  </Button>
                </div>
              </div>
              {sms?.attempt && <div className="account-bind-form" style={{ marginTop: 12 }}>
                <Field label="短信验证码"><input value={code} inputMode="numeric" autoComplete="one-time-code"
                  maxLength={8} placeholder="请输入验证码" disabled={busy}
                  onChange={(event) => setCode(event.target.value.replace(/\D/g, ''))} /></Field>
                <Button variant="primary" onClick={loginWithSms} disabled={busy || !code}>验证并登录</Button>
              </div>}
            </>}
          </div>
        </div>
      </Panel>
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
      message={<><p>解除此 {driveName} 播放账号和已选播放目录的绑定？</p>{message}</>} />}
  </>;
}
