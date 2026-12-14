/* ESLint config for the Vite + React + TypeScript renderer.
 * Uses exactly the plugins already declared in package.json devDependencies
 * (eslint 8, @typescript-eslint 6, eslint-plugin-react-hooks, react-refresh). */
module.exports = {
  root: true,
  env: { browser: true, es2021: true },
  extends: [
    'eslint:recommended',
    'plugin:@typescript-eslint/recommended',
    'plugin:react-hooks/recommended',
  ],
  parser: '@typescript-eslint/parser',
  plugins: ['react-refresh'],
  ignorePatterns: [
    'dist',
    'dist-electron',
    'release',
    'node_modules',
    'src-tauri',
    'tests',
    'scripts',
    'public',
    'vite.config.ts',
    '.eslintrc.cjs',
  ],
  rules: {
    // shadcn-style UI primitives intentionally export the component alongside its
    // cva/variant helper in one file; the fast-refresh warning is DX-only and not
    // applicable to this desktop app (no reliance on HMR fast-refresh guarantees).
    'react-refresh/only-export-components': 'off',
    // Underscore-prefixed args/vars are intentionally unused (matches the codebase).
    '@typescript-eslint/no-unused-vars': ['warn', { argsIgnorePattern: '^_', varsIgnorePattern: '^_' }],
  },
}
