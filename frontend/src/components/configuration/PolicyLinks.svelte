<script lang="ts">
  import { presentation } from '../../lib/shell-configuration';
</script>
{#if $presentation.termsUrl}<a href={$presentation.termsUrl} target="_blank" rel="noreferrer">Terms of service</a>{/if}
{#if $presentation.termsUrl && $presentation.privacyUrl} and {/if}
{#if $presentation.privacyUrl}<a href={$presentation.privacyUrl} target="_blank" rel="noreferrer">Privacy policy</a>{/if}
