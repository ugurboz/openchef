// The ways to install OpenChef, as cargo-dist publishes them (dist-workspace.toml). Before
// the first release only building from source exists (D-086).
export type Method = {
  id: 'brew' | 'script' | 'powershell' | 'source';
  label: string;
  command: string;
};

const RELEASE = 'https://github.com/ugurboz/openchef/releases/latest/download';

const SOURCE: Method = {
  id: 'source',
  label: 'From source',
  command: 'cargo install --git https://github.com/ugurboz/openchef --locked openchef',
};

export function installMethods(released: boolean): Method[] {
  if (!released) return [SOURCE];
  return [
    { id: 'brew', label: 'Homebrew', command: 'brew install ugurboz/tap/openchef' },
    {
      id: 'script',
      label: 'macOS · Linux',
      command: `curl --proto '=https' --tlsv1.2 -LsSf ${RELEASE}/openchef-installer.sh | sh`,
    },
    {
      id: 'powershell',
      label: 'Windows',
      command: `powershell -ExecutionPolicy Bypass -c "irm ${RELEASE}/openchef-installer.ps1 | iex"`,
    },
    SOURCE,
  ];
}
