import api from './index.cjs';
export default api;
export const {
  Lockfile, parse, validate, merge, converge, planConvergence, repair, dependencyClosure, inspect, inspectPeers,
  getCliPath, inspectWorkspace, convergeWorkspace, planWorkspaceConvergence, repairWorkspace,
} = api;
