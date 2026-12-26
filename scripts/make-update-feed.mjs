// Writes latest.json, the feed launchers read to find an update, for a Windows (NSIS) release.
//
//   node scripts/make-update-feed.mjs <version> <asset API url> <installer .sig file> <notes file> <output>
import { readFileSync, writeFileSync } from 'node:fs';

const [version, url, sigFile, notesFile, output] = process.argv.slice(2);
if (!output) {
  console.error('usage: make-update-feed.mjs <version> <asset API url> <.sig file> <notes file> <output>');
  process.exit(1);
}
if (!/^https:\/\/api\.github\.com\/repos\/MineArcadeStudio\/Orbit-Launcher(-BETA)?\/releases\/assets\/\d+$/.test(url)) {
  console.error(`Not one of Orbit's release files: ${url}`);
  process.exit(1);
}
const signature = readFileSync(sigFile, 'utf8').trim();
// Launchers refuse an installer that isn't signed for exactly this version, so stop here instead.
const signedFor = Buffer.from(signature, 'base64').toString('utf8').match(/\tversion:([^\t\r\n]+)/)?.[1];
if (signedFor !== version) {
  console.error(`The installer is signed for version ${signedFor}, not ${version}.`);
  process.exit(1);
}
const build = { signature, url };
const feed = {
  version,
  notes: readFileSync(notesFile, 'utf8').trim(),
  pub_date: new Date().toISOString(),
  platforms: { 'windows-x86_64': build, 'windows-x86_64-nsis': build },
};
writeFileSync(output, `${JSON.stringify(feed, null, 2)}\n`);
console.log(`${output}: ${version}`);
