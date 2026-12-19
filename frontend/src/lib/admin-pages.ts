export const adminPages = {
  login: ['Sign-in methods', 'Identity'],
  email: ['Outgoing email', 'Identity'],
  'app-sources': ['App sources', 'Configuration'],
  'preinstalled-apps': ['Preinstalled apps', 'Resources'],
  networking: ['Networking', 'Configuration'],
  certificates: ['TLS certificates', 'Certificates'],
  maintenance: ['Maintenance message', 'Configuration'],
  'scheduled-tasks': ['Scheduled tasks', 'Tasks'],
  status: ['System status', 'Monitoring'],
  personalization: ['Personalization', 'Configuration'],
  'network-capabilities': ['Network capabilities', 'Resources'],
  stats: ['Usage statistics', 'Monitoring'],
  organization: ['Organization', 'Configuration'],
  'hosting-management': ['Hosting management', 'Configuration'],
} as const;
export type AdminSection = keyof typeof adminPages;
export function isAdminSection(value: string): value is AdminSection {
  return Object.hasOwn(adminPages, value);
}
