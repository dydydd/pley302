import { api } from './shared.jsx';

export function returnToPortal(status) {
  location.replace(status === 403 ? '/portal' : '/admin/login');
}

export async function adminApi(path, options) {
  try {
    return await api(path, options);
  } catch (error) {
    if (!options?.signal?.aborted && [401, 403].includes(error.status)) returnToPortal(error.status);
    throw error;
  }
}
