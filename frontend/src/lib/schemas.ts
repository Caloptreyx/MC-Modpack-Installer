import { z } from 'zod';

export const providerSchema = z.enum(['modrinth', 'curseforge']);
export const modpackSourceSchema = z.enum(['modrinth', 'curseforge', 'upload']);
export const loaderSchema = z.enum(['fabric', 'forge', 'neoforge', 'quilt']);
export const releaseTypeSchema = z.enum(['release', 'beta', 'alpha']);
export const sortModeSchema = z.enum(['relevance', 'downloads', 'follows', 'newest', 'updated']);
export const textFormatSchema = z.enum(['markdown', 'html']);
export const installModeSchema = z.enum(['replace', 'wipe']);
export const verifyAlgorithmSchema = z.enum(['sha1', 'sha256', 'sha512', 'curseforge']);

export type Provider = z.infer<typeof providerSchema>;
export type ModpackSource = z.infer<typeof modpackSourceSchema>;
export type Loader = z.infer<typeof loaderSchema>;
export type ReleaseType = z.infer<typeof releaseTypeSchema>;
export type SortMode = z.infer<typeof sortModeSchema>;
export type InstallMode = z.infer<typeof installModeSchema>;
export type TextFormat = z.infer<typeof textFormatSchema>;
export type VerifyAlgorithm = z.infer<typeof verifyAlgorithmSchema>;

export const modpackSummarySchema = z.object({
  provider: providerSchema,
  id: z.string(),
  slug: z.string(),
  name: z.string(),
  summary: z.string(),
  author: z.string(),
  iconUrl: z.string().nullable(),
  downloads: z.number(),
  follows: z.number(),
  categories: z.array(z.string()),
  loaders: z.array(loaderSchema),
  gameVersions: z.array(z.string()),
  updated: z.coerce.date().nullable(),
  clientOnly: z.boolean(),
  url: z.string(),
});

export type ModpackSummary = z.infer<typeof modpackSummarySchema>;

export const modpackDetailsSchema = z.object({
  provider: providerSchema,
  id: z.string(),
  slug: z.string(),
  name: z.string(),
  summary: z.string(),
  authors: z.array(z.string()),
  iconUrl: z.string().nullable(),
  downloads: z.number(),
  follows: z.number(),
  categories: z.array(z.string()),
  loaders: z.array(loaderSchema),
  gameVersions: z.array(z.string()),
  created: z.coerce.date().nullable(),
  updated: z.coerce.date().nullable(),
  clientOnly: z.boolean(),
  license: z.string().nullable(),
  url: z.string(),
  body: z.string(),
  bodyFormat: textFormatSchema,
  gallery: z.array(
    z.object({
      url: z.string(),
      title: z.string().nullable(),
      description: z.string().nullable(),
    }),
  ),
  links: z.array(
    z.object({
      kind: z.string(),
      url: z.string(),
    }),
  ),
});

export type ModpackDetails = z.infer<typeof modpackDetailsSchema>;

export const modpackVersionSchema = z.object({
  id: z.string(),
  name: z.string(),
  versionNumber: z.string(),
  releaseType: releaseTypeSchema,
  gameVersions: z.array(z.string()),
  loaders: z.array(loaderSchema),
  published: z.coerce.date(),
  downloads: z.number(),
  fileName: z.string(),
  fileSize: z.number(),
  downloadable: z.boolean(),
});

export type ModpackVersion = z.infer<typeof modpackVersionSchema>;

export const versionDetailsSchema = z.object({
  version: modpackVersionSchema,
  changelog: z.string(),
  changelogFormat: textFormatSchema,
});

export type VersionDetails = z.infer<typeof versionDetailsSchema>;

export const filtersSchema = z.object({
  categories: z.array(z.object({ id: z.string(), name: z.string() })),
  gameVersions: z.array(z.string()),
  loaders: z.array(loaderSchema),
});

export type Filters = z.infer<typeof filtersSchema>;

export const missingFileDetailSchema = z.object({
  file: z.string(),
  projectId: z.number(),
  fileId: z.number(),
  url: z.string(),
  sha1: z.string().nullable().default(null),
  fingerprint: z.number().nullable().default(null),
});

export type MissingFileDetail = z.infer<typeof missingFileDetailSchema>;

export const installedModpackSchema = z.object({
  source: modpackSourceSchema,
  projectId: z.string(),
  versionId: z.string(),
  name: z.string(),
  versionName: z.string(),
  iconUrl: z.string().nullable(),
  minecraftVersion: z.string().nullable(),
  loader: loaderSchema.nullable(),
  loaderVersion: z.string().nullable(),
  installedAt: z.coerce.date().nullable(),
  removedClientMods: z.array(z.string()),
  missingFiles: z.array(z.string()),
  missingFileDetails: z.array(missingFileDetailSchema).default([]),
  preservedConfigs: z.array(z.string()).default([]),
});

export type InstalledModpack = z.infer<typeof installedModpackSchema>;

export const dockerImageSchema = z.object({
  name: z.string(),
  image: z.string(),
  javaVersion: z.number().nullable(),
});

export type DockerImage = z.infer<typeof dockerImageSchema>;

export const overviewSchema = z.object({
  providers: z.object({
    modrinth: z.boolean(),
    curseforge: z.boolean(),
  }),
  allowCleanInstall: z.boolean(),
  detected: z.object({
    loader: loaderSchema.nullable(),
    minecraftVersion: z.string().nullable(),
    source: z.enum(['modpack', 'files', 'egg']).nullable(),
  }),
  installed: installedModpackSchema.nullable(),
  dockerImages: z.array(dockerImageSchema),
  currentImage: z.string(),
  canChangeImage: z.boolean(),
  blockedProjects: z.array(z.string()).default([]),
  recommendedProjects: z.array(z.string()).default([]),
});

export type Overview = z.infer<typeof overviewSchema>;

const securityLimitSchema = z.number().int().min(1).max(1099511627776);

export const securityPolicySchema = z.object({
  requireHttps: z.boolean().default(true),
  verifyTls: z.boolean().default(true),
  blockNonGlobalIps: z.boolean().default(true),
  enforceHostAllowlist: z.boolean().default(true),
  blockUrlCredentials: z.boolean().default(true),
  restrictPorts: z.boolean().default(true),
  stripSensitiveHeaders: z.boolean().default(true),
  requireHashes: z.boolean().default(true),
  verifyHashes: z.boolean().default(true),
  verifySizes: z.boolean().default(true),
  maxManifestBytes: securityLimitSchema.default(32 * 1024 * 1024),
  maxModMetadataBytes: securityLimitSchema.default(2 * 1024 * 1024),
  maxResponseBytes: securityLimitSchema.default(64 * 1024 * 1024),
  maxExtractBytes: securityLimitSchema.default(2 * 1024 * 1024 * 1024),
  maxExtractFiles: securityLimitSchema.default(20000),
  maxDecompressionRatio: securityLimitSchema.default(100),
  ratioCheckMinBytes: securityLimitSchema.default(16 * 1024 * 1024),
  installerTimeoutSeconds: securityLimitSchema.default(600),
  requestTimeoutSeconds: securityLimitSchema.default(120),
  maxRedirects: securityLimitSchema.default(10),
  maxRedirectRepeats: securityLimitSchema.default(4),
  panelMaxManifestBytes: securityLimitSchema.default(16 * 1024 * 1024),
  panelMaxArchiveBytes: securityLimitSchema.default(512 * 1024 * 1024),
  panelMaxCentralDirectoryBytes: securityLimitSchema.default(16 * 1024 * 1024),
  panelMaxCurseforgeFiles: securityLimitSchema.default(2000),
  panelMaxRedirects: securityLimitSchema.default(5),
  panelRequestTimeoutSeconds: securityLimitSchema.default(180),
  panelConnectTimeoutSeconds: securityLimitSchema.default(10),
  panelReadTimeoutSeconds: securityLimitSchema.default(30),
});

export type SecurityPolicy = z.infer<typeof securityPolicySchema>;

export const adminSettingsSchema = z.object({
  security: securityPolicySchema,
  modrinthEnabled: z.boolean(),
  curseforgeEnabled: z.boolean(),
  curseforgeConfigured: z.boolean(),
  allowCleanInstall: z.boolean(),
  installerImage: z.string(),
  excludedMods: z.array(z.string()),
  blockedProjects: z.array(z.string()).default([]),
  recommendedProjects: z.array(z.string()).default([]),
});

export type AdminSettings = z.infer<typeof adminSettingsSchema>;

export const updateAdminSettingsSchema = z.object({
  security: securityPolicySchema,
  modrinthEnabled: z.boolean(),
  curseforgeEnabled: z.boolean(),
  curseforgeApiKey: z.string().max(255).optional(),
  allowCleanInstall: z.boolean(),
  installerImage: z.string().min(1).max(255),
  excludedMods: z.array(z.string().min(1).max(128)).max(200),
  blockedProjects: z.array(z.string().min(1).max(128)).max(200),
  recommendedProjects: z.array(z.string().min(1).max(128)).max(200),
});

export type UpdateAdminSettings = z.infer<typeof updateAdminSettingsSchema>;

export const installModpackSchema = z.object({
  provider: providerSchema,
  projectId: z.string(),
  versionId: z.string(),
  mode: installModeSchema,
  acceptEula: z.boolean(),
  dockerImage: z.string().optional(),
});

export type InstallModpack = z.infer<typeof installModpackSchema>;

export const uploadInstallModpackSchema = z.object({
  source: z.literal('upload'),
  packName: z.string().min(1).max(128).optional(),
  versionName: z.string().min(1).max(64).optional(),
  mode: installModeSchema,
  acceptEula: z.boolean(),
  dockerImage: z.string().optional(),
});

export type UploadInstallModpack = z.infer<typeof uploadInstallModpackSchema>;

export const verifyUploadResponseSchema = z.object({
  matches: z.boolean(),
  sha1: z.string().nullable().default(null),
});

export type VerifyUploadResponse = z.infer<typeof verifyUploadResponseSchema>;
