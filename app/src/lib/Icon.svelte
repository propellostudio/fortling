<script lang="ts" module>
  const paths = {
    chevron: "M6 9l6 6 6-6",
    close: "M6 6l12 12M18 6L6 18",
    search: "M11 18a7 7 0 100-14 7 7 0 000 14zM20 20l-4-4",
    panel: "M4 5h16v14H4zM14 5v14",
    settings: "M4 7h9M17 7h3M4 17h3M11 17h9M15 9a2 2 0 100-4 2 2 0 000 4zM9 19a2 2 0 100-4 2 2 0 000 4z",
    reload: "M20 11a8 8 0 10-2.3 5.7M20 4v7h-7",
    external: "M14 4h6v6M20 4l-9 9M18 14v5H5V6h5",
    clip: "M20 11l-8.5 8.5a5 5 0 01-7-7L13 4a3.3 3.3 0 014.7 4.7l-8.5 8.5a1.7 1.7 0 01-2.4-2.4L14 7.5",
    copy: "M9 9h11v11H9zM5 15H4V4h11v1",
    command: "M5 7l5 5-5 5M12 18h7",
    file: "M6 3h8l4 4v14H6zM14 3v4h4",
    network: "M12 21a9 9 0 100-18 9 9 0 000 18zM3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18",
    secret: "M15 11a4 4 0 100-8 4 4 0 000 8zM12.2 9.8L4 18v3h3l1-1v-2h2l3.5-3.5",
    blocked: "M12 21a9 9 0 100-18 9 9 0 000 18zM5.6 5.6l12.8 12.8",
    warning: "M12 4L2.5 20h19zM12 10v4M12 17v.1",
    machine: "M4 5h16v6H4zM4 13h16v6H4zM8 8v.1M8 16v.1",
  };
  export type IconName = keyof typeof paths;
</script>

<script lang="ts">
  let { name, size = 16 }: { name: IconName; size?: number } = $props();
</script>

<svg
  width={size}
  height={size}
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width="1.75"
  stroke-linecap="round"
  stroke-linejoin="round"
  aria-hidden="true"><path d={paths[name]}></path></svg
>

<style>
  svg {
    display: block;
    flex: none;
  }
</style>
