/** Effective pnpm settings. Set packageManager to an exact pnpm@version to override the version inferred from the manifest and bootstrap lock. */
export type Configuration = Record<string, unknown> & { packageManager?: string }
export type Manifest = Record<string, unknown>
export type Manifests = Record<string, Manifest>
export type Patches = Record<string, string>
export type DocumentKind = 'project' | 'environment'
export type LockInput = string | Lockfile

export interface FormatOptions {
  /** Emit canonical pnpm key order and YAML formatting (preserving overrides order). */
  canonical?: boolean
  /** Choose the pnpm major for v9 key ordering. The document defines its own format. */
  pnpmMajor?: number
}
export interface ParseOptions {
  /** Exact pnpm version for patch selection and default key ordering. Defaults to the bootstrap pin. */
  pnpmVersion?: string
}
export interface ValidateOptions extends ParseOptions {
  /** Fail if any snapshots or packages are unreachable from importers. */
  noOrphans?: boolean
  /** Fail if key order or YAML formatting diverges from canonical pnpm output. */
  canonical?: boolean
  /** Choose the pnpm major for v9 key ordering. The document defines its own format. */
  pnpmMajor?: number
}

export class Lockfile {
  private constructor()
  toYaml(options?: FormatOptions): Promise<string>
  document(kind: DocumentKind): Promise<Record<string, unknown> | null>
}

export type RegistryRequest =
  | { kind: 'version'; name: string; selector: string }
  | { kind: 'manifest'; name: string; version: string }
export type RegistryEvidence =
  | { request: RegistryRequest; manifest: Manifest; registry: string; includeTarball?: boolean }
  | { unavailableManifest: { name: string; version: string } }

export interface MergeContext {
  target: 'ours' | 'theirs'
  /** All final workspace members, including ".". */
  manifests: Manifests
  /** Base, ours, theirs. */
  configurations: [Configuration, Configuration, Configuration]
  configuration: Configuration
  patches?: Patches
  registry?: RegistryEvidence[]
}
export interface ManifestChange {
  importer: string
  before?: Manifest | null
  after?: Manifest | null
}
export interface SelectionOptions {
  strategy?: 'installed' | 'stable'
  /** Keep the listed direct pins and transitive version updates below them. */
  keepInstalled?: Array<{ importer: string; name: string }>
}

export interface ConvergeDelta {
  snapshotsAdded: number
  ofExistingReleases: number
  packagesAdded: number
  snapshotsRemoved: number
  packagesRemoved: number
  versionChanges: number
  peerRebindings: number
  snapshotChanges: number
  artifactChanges: number
  catalogChanges: number
  roleChanges: number
  changedImporters: string[]
  additionalWorkspaces: string[]
}

export interface ConvergeDecision {
  kind: 'required' | 'restored' | 'choice' | 'unresolved'
  path: string[]
  /** Zero-based index of the parent edge in this group's decisions, or null at the root. */
  parentDecision: number | null
  reason: string
  baseline: string | null
  installed: string | null
  converged: string | null
  alternatives: string[]
  limited: boolean
}

export interface ConvergeReport {
  schemaVersion: 1
  strategy: 'installed' | 'stable'
  installed: ConvergeDelta
  converged: ConvergeDelta
  groups: Array<{
    path: string[]
    examplePath: string[] | null
    changedImporters: string[]
    additionalWorkspaces: string[]
    decisions: ConvergeDecision[]
  }>
}
export interface ConvergePlan { yaml: string; report: ConvergeReport }

export interface ConvergeOptions extends SelectionOptions {
  baselineConfiguration?: Configuration
  configuration?: Configuration
  patches?: Patches
  registry?: RegistryEvidence[]
  noOrphans?: boolean
  canonical?: boolean
}
export interface RepairContext {
  manifests: Manifests
  configuration: Configuration
  parents?: Array<{ yaml: string; configuration: Configuration }>
  patches?: Patches
  registry?: RegistryEvidence[]
  noOrphans?: boolean
  /** Workspace manifests contain post-hook declarations before overrides are applied. Use effectiveRegistryManifests separately for registry evidence. */
  effectiveManifests?: boolean
  /** All supplied registry manifests have already been processed by the target package extensions and readPackage hook. */
  effectiveRegistryManifests?: boolean
  rootless?: boolean
  canonical?: boolean
}
export interface DependencyClosure {
  importers: string[]
  packages: string[]
  snapshots: string[]
}
export interface PeerIssue {
  snapshot: string
  peer: string
  wanted: string
  resolved: string | null
}
export interface Conflict {
  document: DocumentKind
  path: string[]
  kind: 'bothChanged' | 'deleteModify' | 'sharedDependency'
  base: unknown
  ours: unknown
  theirs: unknown
}
export type LockfileError = Error & (
  | { code: 'CONFLICTS'; details: { conflicts: Conflict[] } }
  | { code: 'INVALID_GRAPH'; details: { issues: Array<{ document: DocumentKind; path: string[]; message: string }> } }
  | { code: 'RESOLUTION_REQUIRED'; details: { path: string[]; reason: string; request: RegistryRequest | null } }
  | { code: 'INVALID_MANIFEST'; details: { importer: string } }
  | { code: 'MANIFEST_MISMATCH'; details: { importer: string; side: string; reason: string } }
  | { code: 'GLOBAL_CONFIGURATION_CHANGED'; details: { importer: string; field: string } }
  | { code: 'UNSUPPORTED_VERSION'; details: { version: unknown } }
  | { code: 'INVALID_YAML' | 'INVALID_DOCUMENT' | 'WORKSPACE_INPUT' | 'OUTPUT_MISMATCH'; details: null }
  | { code: 'CLI_FAILED'; exitCode: number | null; signal: string | null }
)

export function parse(yaml: string, options?: ParseOptions): Promise<Lockfile>
export function validate(lock: LockInput, options?: ValidateOptions): Promise<void>
export function dependencyClosure(lock: LockInput, importer: string, options?: ParseOptions): Promise<DependencyClosure>
export interface Inspection {
  summary: { workspaces: number; packages: number; snapshots: number; reachableSnapshots: number }
  peerPolicy: 'semver' | 'pnpm9' | 'pnpm10' | 'pnpm11' | 'pnpm12' | 'unspecified'
  /** More specific range matching rules for pnpm 12.22 and later. */
  peerRangePolicy?: 'pnpm12Strict' | 'pnpm12UpdatedWildcards' | 'pnpm12NpmRanges'
  peers: Array<{
    status: 'missing' | 'outOfRange' | 'unknown' | 'allowed'
    requester: string
    peer: string
    wanted: string
    provider: string
    resolvedVersion: string | null
    disposition: 'accepted' | 'rejected' | 'unknown'
    reason: 'providerVersion' | 'opaqueSpecifier' | 'packageManager' | null
    exception: string | null
    bindings: Array<{ snapshot: string; reference: string | null }>
    matchingVersionsInLock: string[]
    /** Importers with a direct dependency edge to a requester snapshot. */
    directWorkspaces: string[]
    /** Importers that reach a requester through any recorded path, including direct edges. */
    reachableWorkspaces: string[]
    /** A shortest path from a workspace to the requester, or null when unreachable. */
    examplePath: string[] | null
  }>
  multiplicity: Array<{ name: string; releases: Array<{ id: string; version: string | null; snapshots: number }> }>
  externalLinks: Array<{ sourceKind: 'importer' | 'snapshot'; from: string; dependency: string; target: string }>
}
export function inspect(lock: LockInput, options?: { configuration?: Configuration; manifests?: Manifests }): Promise<Inspection>
/** Uses the same pnpm version matching policy as inspect, including when the version is unknown. */
export function inspectPeers(lock: LockInput, options?: { configuration?: Configuration; manifests?: Manifests }): Promise<PeerIssue[]>
/** Merge the branches against their ancestor. A conflict or unresolved selection rejects with a LockfileError. */
export function merge(base: LockInput, ours: LockInput, theirs: LockInput, context?: MergeContext, options?: FormatOptions): Promise<string>
/** For a pnpm version migration, include every final workspace manifest in changes. */
export function converge(baseline: LockInput, candidate: LockInput, changes: ManifestChange[], options?: ConvergeOptions): Promise<string>
export function planConvergence(baseline: LockInput, candidate: LockInput, changes: ManifestChange[], options?: ConvergeOptions): Promise<ConvergePlan>
/** Repair the dependencies reachable from the supplied projects. Use validate() to check all recorded references. */
export function repair(yaml: string, context: RepairContext): Promise<string>

export interface WorkspaceOptions {
  cwd?: string | URL
  allowNetwork?: boolean
  noOrphans?: boolean
  canonical?: boolean
  signal?: AbortSignal
}
/** Absolute path to the bundled Rust CLI, suitable for spawn() or a Git driver. */
export function getCliPath(): string
export function inspectWorkspace(options?: Pick<WorkspaceOptions, 'cwd' | 'signal'>): Promise<Inspection>
export function convergeWorkspace(ref: string, options?: WorkspaceOptions & SelectionOptions): Promise<string>
export function planWorkspaceConvergence(ref: string, options?: WorkspaceOptions & SelectionOptions): Promise<ConvergePlan>
export function repairWorkspace(ref?: string, options?: WorkspaceOptions): Promise<string>

declare const api: {
  Lockfile: typeof Lockfile
  parse: typeof parse
  validate: typeof validate
  merge: typeof merge
  converge: typeof converge
  planConvergence: typeof planConvergence
  repair: typeof repair
  dependencyClosure: typeof dependencyClosure
  inspect: typeof inspect
  inspectPeers: typeof inspectPeers
  getCliPath: typeof getCliPath
  inspectWorkspace: typeof inspectWorkspace
  convergeWorkspace: typeof convergeWorkspace
  planWorkspaceConvergence: typeof planWorkspaceConvergence
  repairWorkspace: typeof repairWorkspace
}
export default api
