// Adds the installers of one platform to the draft release prepared by
// prepare-draft-release.cjs. actions/github-script supplies the client; tests
// inject API doubles.
const { readFileSync, readdirSync } = require('node:fs');
const { join } = require('node:path');

const installer = /\.(dmg|msi|deb|rpm|AppImage)$|-setup\.exe$/;

module.exports = async function uploadReleaseAssets({ github, context, core, releaseId, directory }) {
  if (context.eventName !== 'push' || !context.ref?.startsWith('refs/tags/')) throw new Error('Release assets require a tag push');
  const id = Number(releaseId);
  if (!Number.isSafeInteger(id) || id <= 0) throw new Error('Prepared release ID is missing or invalid');
  const names = readdirSync(directory).filter((name) => installer.test(name)).sort();
  if (!names.length) throw new Error(`No installer found in ${directory}`);

  const release = (await github.rest.repos.getRelease({ ...context.repo, release_id: id })).data;
  const tag = context.ref.slice('refs/tags/'.length);
  if (release.id !== id || !release.draft || release.tag_name !== tag) {
    throw new Error(`Release ${id} is not the prepared draft for ${tag}; refusing to modify it`);
  }
  const existing = await github.paginate(github.rest.repos.listReleaseAssets, { ...context.repo, release_id: id, per_page: 100 });
  for (const name of names) {
    try {
      // A rerun of a failed platform finds the files of its first attempt.
      for (const asset of existing.filter((asset) => asset.name === name)) {
        await github.rest.repos.deleteReleaseAsset({ ...context.repo, asset_id: asset.id });
      }
      const data = readFileSync(join(directory, name));
      await github.rest.repos.uploadReleaseAsset({
        ...context.repo, release_id: id, name, data,
        headers: { 'content-type': 'application/octet-stream', 'content-length': data.length },
      });
    } catch (error) {
      // Never log Octokit error messages: they can contain credentials.
      throw new Error(`Cannot upload ${name} to draft release ${id}: HTTP ${Number.isInteger(error?.status) ? error.status : 'unknown'}`);
    }
    core.info(`Uploaded ${name} to draft release ${id}`);
  }
};
