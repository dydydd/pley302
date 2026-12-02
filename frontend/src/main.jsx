import { createRoot } from 'react-dom/client';
import { AdminApp } from './admin.jsx';
import { PortalApp } from './portal.jsx';
import { ToastProvider } from './shared.jsx';

const root = document.getElementById('root');
createRoot(root).render(<ToastProvider>{root.dataset.app === 'admin' ? <AdminApp /> : <PortalApp />}</ToastProvider>);
