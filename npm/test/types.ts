import locksmith, {
  parse,
  validate,
  merge,
  converge,
  planConvergence,
  planWorkspaceConvergence,
  repair,
  dependencyClosure,
  inspect,
  inspectPeers,
  getCliPath,
  inspectWorkspace,
  convergeWorkspace,
  repairWorkspace,
  type FormatOptions,
  type ValidateOptions,
  type MergeContext,
  type LockfileError,
} from 'es-locksmith';

export async function resolve(yaml: string, context: MergeContext): Promise<string> {
  const parsed = await parse(yaml);
  await parse(yaml, { pnpmVersion: '12.30.1' });
  const validateOpts: ValidateOptions = { noOrphans: true, canonical: true, pnpmMajor: 9 };
  await validate(parsed, validateOpts);
  const formatOpts: FormatOptions = { canonical: true, pnpmMajor: 9 };
  const _formatted: string = await parsed.toYaml(formatOpts);
  const _closure = await dependencyClosure(parsed, '.');
  await validate(parsed, { pnpmVersion: '12.30.1' });
  await dependencyClosure(parsed, '.', { pnpmVersion: '12.30.1' });
  const _peers = await inspectPeers(parsed);
  void _formatted;
  void _closure;
  void _peers;
  try {
    return await merge(parsed, yaml, parsed, context, formatOpts);
  } catch (error) {
    const failure = error as LockfileError;
    if (failure.code === 'RESOLUTION_REQUIRED' && failure.details.request) {
      return repair(yaml, {
        manifests: context.manifests,
        configuration: context.configuration,
        noOrphans: true,
        canonical: true,
      });
    }
    throw error;
  }
}

export async function affectedWorkspaces(yaml: string): Promise<string[][]> {
  const report = await inspect(yaml);
  return report.peers.map(group => group.reachableWorkspaces);
}

export async function inWorktree(cwd: URL, signal: AbortSignal) {
  const _cli: string = getCliPath();
  void _cli;
  await inspectWorkspace({ cwd, signal });
  const plan = await planWorkspaceConvergence('HEAD', { cwd, signal, strategy: 'stable' });
  const decisions = await planConvergence(plan.yaml, plan.yaml, [], { keepInstalled: [{ importer: '.', name: 'foo' }] });
  const affected: string[] = decisions.report.converged.additionalWorkspaces;
  void affected;
  await repairWorkspace('HEAD', { cwd, noOrphans: true, canonical: true, signal });
  await converge(await parse(''), '', [], { noOrphans: true, canonical: true });
  return locksmith.convergeWorkspace('origin/main', {
    cwd,
    allowNetwork: true,
    noOrphans: true,
    canonical: true,
    signal,
  });
}

export function workspaceFailure(error: LockfileError): { exitCode: number | null; signal: string | null } | null {
  if (error.code === 'CLI_FAILED') {
    return { exitCode: error.exitCode, signal: error.signal };
  }
  return null;
}
