import { useState } from 'react';

export function MediaProgressCard({
  image, title, titleMeta, icon: Icon, state, summary, percent, progressLabel, metrics, footer, children,
}) {
  const [failedImage, setFailedImage] = useState(null);
  const poster = image && image !== failedImage;
  return <article className="media-progress-card" data-state={state}>
    {poster && <div className="media-progress-poster">
      <img src={image} alt="" loading="lazy" onError={() => setFailedImage(image)} />
    </div>}
    <div className="media-progress-body">
      <header>
        {!poster && <span className="media-progress-icon"><Icon size={18} aria-hidden="true" /></span>}
        <div>
          <h3>{title} {titleMeta && <small>{titleMeta}</small>}</h3>
          <p className="muted">{summary}</p>
        </div>
      </header>
      <div className="media-progress-metrics">
        {metrics}
        <strong>{percent == null ? '进度未知' : Math.floor(percent) + '%'}</strong>
      </div>
      {percent == null ? <div className="media-progress-track" aria-hidden="true" />
        : <progress aria-label={progressLabel} max="100" value={percent} />}
      <footer>{footer}</footer>
      {children}
    </div>
  </article>;
}
