const fs = require('node:fs/promises');
const path = require('node:path');

module.exports = async ({ electronPlatformName, appOutDir, packager }) => {
  if (electronPlatformName !== 'linux') return;

  const launcher = path.join(appOutDir, packager.executableName);
  await fs.rename(launcher, `${launcher}.bin`);
  // Electron chooses the display backend before loading main.js.
  await fs.writeFile(launcher, `#!/bin/sh
exec "$0.bin" --ozone-platform=x11 "$@"
`, { mode: 0o755 });
};
