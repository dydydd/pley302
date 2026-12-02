import { createRoot } from 'react-dom/client';
import { AdminApp } from './admin.jsx';
import { PortalApp } from './portal.jsx';

const root = document.getElementById('root');
createRoot(root).render(root.dataset.app === 'admin' ? <AdminApp /> : <PortalApp />);
