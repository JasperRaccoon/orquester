export default {
  name: "info",
  about: "liveness, info and the two configs on both transports",
  async run(d) {
    await d.start();
    await d.get("/health", { auth: null });
    for (const via of ["tcp", "unix"]) {
      await d.get("/api/info", { via });
      await d.get("/api/config/daemon", { via });
      await d.get("/api/config/client", { via });
    }
    await d.stop();
    d.recordAppdir();
    d.recordLogs();
  }
};
