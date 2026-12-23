function callCanary(): never {
  throw new Error("Renderer loading canary must stop before renderer calls.");
}
export { callCanary as runProjectDashboard, callCanary as runTextMonitor };

process.stderr.write("renderer-loading-canary\n");
throw new Error("Renderer loading canary reached.");
