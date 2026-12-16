<script lang="ts">
  import { AdminMonitoring } from '../generated/shell';
  import type { ShellConnection } from '../lib/connection';
  import { taskPage } from '../lib/grain-management';
  import { unwrap } from '../lib/results';
  import Panel from '../components/ui/Panel.svelte';
  import ScheduledTasks from '../ScheduledTasks.svelte';

  let { connection }: { connection: ShellConnection; section: string } = $props();

  async function load(after: string) {
    const service = connection.account.adminMonitoring().getService(AdminMonitoring);
    try {
      const request = service.listScheduledTasks(p => { p.after = after; });
      const response = await connection.run(request.promise(), 'Load scheduled tasks');
      return taskPage(unwrap(response.result));
    } finally {
      service.client.close();
    }
  }
</script>

<Panel>
  <h1>Scheduled tasks</h1>
  <ScheduledTasks {load} />
</Panel>
