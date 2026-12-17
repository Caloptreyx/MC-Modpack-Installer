import { defineEnglishItem, defineTranslations } from 'shared';

const translations = defineTranslations({
  items: {
    modpack: defineEnglishItem('Modpack', 'Modpacks'),
    version: defineEnglishItem('Version', 'Versions'),
    image: defineEnglishItem('Image', 'Images'),
  },
  translations: {
    providers: {
      modrinth: 'Modrinth',
      curseforge: 'CurseForge',
      upload: 'Uploaded',
    },
    loaders: {
      fabric: 'Fabric',
      forge: 'Forge',
      neoforge: 'NeoForge',
      quilt: 'Quilt',
      unknown: 'Unknown',
    },
    releaseTypes: {
      release: 'Release',
      beta: 'Beta',
      alpha: 'Alpha',
    },
    pages: {
      server: {
        modpacks: {
          title: 'Modpacks',
          detected: 'Detected {source}',
          detectedSource: {
            modpack: 'from the installed modpack',
            files: 'from the server files',
            egg: 'from the server egg',
          },
          notDetected: 'No mod loader detected on this server',
          blocked: {
            title: 'No modpack platforms available',
            content: 'Modrinth and CurseForge are disabled. Ask an administrator to enable one of them.',
          },
          browse: {
            searchPlaceholder: 'Search modpacks…',
            sort: 'Sort by',
            sorts: {
              relevance: 'Relevance',
              downloads: 'Downloads',
              follows: 'Follows',
              newest: 'Newest',
              updated: 'Recently updated',
            },
            loader: 'Mod loader',
            gameVersion: 'Minecraft version',
            category: 'Category',
            anyLoader: 'Any loader',
            anyVersion: 'Any version',
            anyCategory: 'Any category',
            hideClientOnly: 'Hide client-only packs',
            matchServer: 'Match this server',
            matchServerHint: 'Only show packs for {loader} on Minecraft {version}',
            clearFilters: 'Clear filters',
            uploadModpack: 'Upload modpack',
            recommended: {
              title: 'Recommended modpacks',
            },
            results: '{count} modpacks',
            curseforgeUnavailable: 'CurseForge needs an API key configured by an administrator.',
            empty: {
              title: 'No modpacks found',
              description: 'Try a different search term or remove some filters.',
            },
          },
          card: {
            by: 'by {author}',
            downloads: '{count} downloads',
            follows: '{count} follows',
            updated: 'Updated',
            clientOnly: 'Client only',
            clientOnlyHint: 'The author marked this modpack as not supported on servers.',
            blocked: 'Blocked',
            blockedHint: 'This modpack has been blocked by an administrator.',
            install: 'Install',
            view: 'View details',
          },
          installed: {
            title: 'Installed modpack',
            version: 'Version {version}',
            installedAt: 'Installed',
            updateAvailable: 'Update available: {version}',
            updateUnavailable: 'Update {version} blocks third-party downloads',
            upToDate: 'Up to date',
            checking: 'Checking for updates…',
            checkFailed: 'Could not check for updates',
            update: 'Update',
            reinstall: 'Reinstall',
            view: 'View',
            missingFiles:
              '{count} file(s) could not be downloaded automatically. See **MODPACK-MISSING-FILES.txt** in the server files.',
            missingSectionTitle: 'Missing CurseForge files ({count})',
            missingSectionDescription:
              'These files block third-party downloads on CurseForge. Download each file from CurseForge, then upload or drop the .jar below to verify and install it.',
            downloadOnCurseforge: 'Download',
            uploadJar: 'Upload .jar',
            uploadingJar: 'Verifying…',
            uploadSuccess: 'Verified and installed {file}.',
            dropUnmatched:
              'Could not match {file} to a listed missing file. Use the Upload button on the matching row.',
            missingNoVerification: 'No hash available for automatic verification; upload manually to mods/.',
            preservedConfigsTitle: '{count} user-edited config file(s) preserved',
            preservedConfigsDescription:
              'Your customized configs were kept intact. New pack defaults were saved beside them with a **.modpack-new** suffix:',
            removedMods: '{count} client-only mod(s) were removed from the server.',
          },
          details: {
            back: 'Back to modpacks',
            by: 'by {authors}',
            install: 'Install modpack',
            openOn: 'Open on {provider}',
            blocked: 'This modpack has been **blocked by an administrator** and cannot be installed.',
            stats: {
              downloads: 'Downloads',
              follows: 'Follows',
              created: 'Published',
              updated: 'Updated',
              license: 'License',
            },
            links: {
              website: 'Website',
              source: 'Source',
              issues: 'Issues',
              wiki: 'Wiki',
              discord: 'Discord',
              donation: 'Donate',
            },
            tabs: {
              description: 'Description',
              versions: 'Versions',
              gallery: 'Gallery',
            },
            clientOnly:
              'The author marked this modpack as **not supported on servers**. It will most likely not start as a dedicated server.',
            installedHere: 'This modpack is installed on the server (version {version}).',
            emptyDescription: 'This modpack has no description.',
            unknownProvider: 'Unknown modpack platform.',
          },
          versions: {
            searchPlaceholder: 'Search versions…',
            allLoaders: 'All loaders',
            allGameVersions: 'All Minecraft versions',
            allReleaseTypes: 'All types',
            compatible: 'Compatible with this server',
            columns: {
              version: 'Version',
              type: 'Type',
              gameVersions: 'Minecraft',
              loaders: 'Loaders',
              published: 'Published',
              downloads: 'Downloads',
              size: 'Size',
            },
            installed: 'Installed',
            notDownloadable: 'The author does not allow third-party downloads of this version.',
            moreGameVersions: '+{count} more',
            changelog: 'Changelog',
            install: 'Install',
            empty: 'No versions match the selected filters.',
            changelogModal: {
              title: 'Changelog · {version}',
              empty: 'This version has no changelog.',
            },
          },
          gallery: {
            empty: 'This modpack has no gallery images.',
          },
          install: {
            title: 'Install {name}',
            loader: 'Mod loader',
            gameVersion: 'Minecraft version',
            version: 'Modpack version',
            detectedOption: '{value} (detected)',
            noVersions: 'No installable version matches this loader and Minecraft version.',
            versionOption: '{name} · {type}',
            mode: 'Install mode',
            modes: {
              replace: 'Keep worlds & settings',
              replaceDescription:
                'Replaces the mods, mod loader and modpack configs. Worlds, server.properties, whitelists and bans are kept.',
              wipe: 'Clean install',
              wipeDescription: 'Deletes **all** server files, including worlds, before installing.',
              wipeDisabled: 'Clean installs have been disabled by an administrator.',
              wipeNoPermission: 'Clean installs need the permission to reinstall the server.',
              replaceNoPermission:
                'Keeping worlds & settings needs the permissions to reinstall the server and to create and delete files.',
            },
            dockerImage: 'Java version (docker image)',
            dockerImageDescription: 'Minecraft {version} needs Java {java}.',
            dockerImageCurrent: '{name} (current)',
            dockerImageRecommended: '{name} (recommended)',
            dockerImageMismatch:
              'The current docker image provides Java {current}, but Minecraft {version} needs Java {java}. The server may not start.',
            acceptEula: 'I accept the [Minecraft EULA](https://aka.ms/MinecraftEULA)',
            createBackup: 'Create backup before installing',
            createBackupDescription: 'Creates a server backup before replacing or wiping any files.',
            creatingBackup: 'Creating backup…',
            backupFailed: 'Backup failed — installation aborted: {error}',
            warnings: {
              loaderChange: 'The server currently runs **{current}**. Installing replaces it with **{next}**.',
              versionChange: 'The server changes from Minecraft **{current}** to **{next}**.',
              clientOnly: 'This modpack is marked as client-only and will most likely not run on a server.',
              notDownloadable: 'The author does not allow third-party downloads of this version.',
              serverBusy: 'The server is currently installing or restoring a backup.',
              blocked: 'This modpack has been blocked by an administrator and cannot be installed.',
              lowRam:
                'This server only has **{memory} MiB** of RAM allocated. Modded Minecraft typically needs at least **2048 MiB (2 GiB)** to start reliably.',
              largePackRam:
                'This server has **{memory} MiB** of RAM allocated, while this looks like a large modpack. At least **4096 MiB (4 GiB)** is recommended.',
            },
            notice:
              'The server is stopped and reinstalled with this modpack. Installation progress is shown in the console.',
            submit: 'Install',
            toast: 'Installing {name}. Follow the progress in the console.',
          },
          upload: {
            title: 'Upload custom modpack',
            dropzoneTitle: 'Drop a .mrpack or CurseForge .zip modpack here',
            dropzoneSubtitle: 'Supports Modrinth (.mrpack) and CurseForge (.zip) modpack archives.',
            chooseFile: 'Choose file',
            changeFile: 'Change file',
            parsing: 'Inspecting archive…',
            formatModrinth: 'Modrinth (.mrpack)',
            formatCurseforge: 'CurseForge (.zip)',
            packName: 'Modpack name',
            versionName: 'Version',
            modsCount: '{count} mod(s)',
            curseforgeKeyMissing:
              'CurseForge is not configured with an API key on this panel. Installing a CurseForge .zip requires an administrator to configure one.',
            uploading: 'Uploading modpack ({percent}%)…',
            starting: 'Starting installation…',
            submit: 'Upload & install',
            toast: 'Installing {name}. Follow the progress in the console.',
          },
        },
      },
      admin: {
        modpacks: {
          tabs: {
            providers: 'Platforms',
            installation: 'Installation',
            policies: 'Policies',
            security: 'Security',
          },
          providers: {
            modrinth: 'Enable Modrinth',
            modrinthDescription: 'Browse and install modpacks from modrinth.com. No API key needed.',
            curseforge: 'Enable CurseForge',
            curseforgeDescription: 'Browse and install modpacks from curseforge.com. Requires an API key.',
            apiKey: 'CurseForge API key',
            apiKeyDescription:
              'Create a key at [console.curseforge.com](https://console.curseforge.com/). It is stored encrypted and never sent to users.',
            apiKeyConfigured: 'A key is configured. Enter a new key to replace it.',
            apiKeyPlaceholder: 'Paste your CurseForge API key',
            verify: 'Test key',
            remove: 'Remove key',
            verified: 'CurseForge accepted the API key.',
            status: {
              configured: 'Configured',
              missing: 'Not configured',
            },
          },
          installation: {
            allowCleanInstall: 'Allow clean installs',
            allowCleanInstallDescription:
              'Let users delete all server files (including worlds) when installing a modpack.',
            installerImage: 'Installer image',
            installerImageDescription:
              'Docker image the installation runs in. It needs Python 3.12 or newer with glibc (e.g. python:3.13-slim).',
            excludedMods: 'Additional client-only mods',
            excludedModsDescription:
              'Removed from the server after installing. Enter mod ids (e.g. oculus) or filename patterns (e.g. *-client-*.jar).',
          },
          security: {
            info: 'These administrator-only policies apply to installer downloads and archives, including redirects. Configure them to suit your network and installation requirements. Filesystem path, symlink, secret and execution isolation protections always remain enabled. Limits must be positive integers.',
            requireHttps: 'Require HTTPS',
            requireHttpsDescription: 'Disable to also allow HTTP. Other URL schemes are always blocked.',
            verifyTls: 'Verify TLS certificates',
            verifyTlsDescription:
              'Validate HTTPS certificates and hostnames. Disabling permits man-in-the-middle attacks.',
            blockNonGlobalIps: 'Block non-global IP addresses',
            blockNonGlobalIpsDescription:
              'Reject private, loopback, link-local, reserved and other non-global addresses.',
            enforceHostAllowlist: 'Enforce download host allowlists',
            enforceHostAllowlistDescription:
              'Restrict downloads and redirects to approved platform, loader and runtime hosts.',
            blockUrlCredentials: 'Block credentials in URLs',
            blockUrlCredentialsDescription: 'Reject download URLs containing a username or password.',
            restrictPorts: 'Restrict download ports',
            restrictPortsDescription: 'Allow only the standard port for the URL scheme (HTTPS 443 or HTTP 80).',
            stripSensitiveHeaders: 'Strip sensitive redirect headers',
            stripSensitiveHeadersDescription:
              'Remove Authorization and Cookie headers when redirecting to another host.',
            requireHashes: 'Require mod file hashes',
            requireHashesDescription:
              'Reject mod downloads without a cryptographic hash where the pack format requires one.',
            verifyHashes: 'Verify supplied hashes',
            verifyHashesDescription:
              'Compare downloaded content against all hashes supplied by the platform or modpack.',
            verifySizes: 'Verify declared file sizes',
            verifySizesDescription:
              'Compare downloads against sizes declared by the modpack. Incomplete HTTP transfers are always rejected.',
            maxManifestBytes: 'Maximum manifest size (bytes)',
            maxModMetadataBytes: 'Maximum mod metadata size (bytes)',
            maxResponseBytes: 'Maximum API response size (bytes)',
            maxExtractBytes: 'Maximum extracted archive size (bytes)',
            maxExtractFiles: 'Maximum extracted archive file count',
            maxDecompressionRatio: 'Maximum decompression ratio',
            ratioCheckMinBytes: 'Decompression ratio check threshold (bytes)',
            installerTimeoutSeconds: 'Loader installer timeout (seconds)',
            requestTimeoutSeconds: 'Download and API request timeout (seconds)',
            maxRedirects: 'Maximum download redirects',
            maxRedirectRepeats: 'Maximum repeated redirects to the same URL',
            panelMaxManifestBytes: 'Panel manifest size limit (bytes)',
            panelMaxArchiveBytes: 'Panel uploaded/fallback archive size limit (bytes)',
            panelMaxCentralDirectoryBytes: 'Panel ZIP central directory size limit (bytes)',
            panelMaxCurseforgeFiles: 'Panel CurseForge manifest file limit',
            panelMaxRedirects: 'Panel archive redirect limit',
            panelRequestTimeoutSeconds: 'Panel archive request timeout (seconds)',
            panelConnectTimeoutSeconds: 'Panel archive connection timeout (seconds)',
            panelReadTimeoutSeconds: 'Panel archive read timeout (seconds)',
            restoreDefaults: 'Restore defaults',
            restoreDefaultsWarning:
              'This will immediately save and apply the default security policies and limits, replacing your customizations. Other unsaved settings will not be saved or reset. Do you want to continue?',
            invalidLimit: 'Enter an integer between 1 and 1099511627776.',
          },
          policies: {
            blockedProjects: 'Blocked modpacks',
            blockedProjectsDescription:
              'Prevent servers from installing specific modpacks. Enter as modrinth:<id-or-slug> or curseforge:<id> (e.g. modrinth:fabulously-optimized, curseforge:925200).',
            recommendedProjects: 'Recommended modpacks',
            recommendedProjectsDescription:
              'Featured in a Recommended strip at the top of the modpack browser. Enter as modrinth:<id-or-slug> or curseforge:<id>.',
            invalidEntries: 'Invalid format: {entries}. Use modrinth:<id-or-slug> or curseforge:<id>.',
          },
          button: {
            save: 'Save',
          },
          toast: {
            saved: 'Settings saved.',
          },
        },
      },
    },
  },
});

export const useExtTranslations = translations.useTranslations.bind(translations);
export const getExtTranslations = translations.getTranslations.bind(translations);

export default translations;
