import { createRoot } from 'react-dom/client';
import { AdminApp } from './admin.jsx';
import { PortalApp, SetupApp } from './portal.jsx';
import { ToastProvider } from './shared.jsx';

const root = document.getElementById('root');
const App = root.dataset.app === 'admin' ? AdminApp : location.pathname === '/setup' ? SetupApp : PortalApp;
createRoot(root).render(<ToastProvider><App /></ToastProvider>);
