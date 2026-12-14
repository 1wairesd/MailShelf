import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
// Self-hosted fonts (local-first: no external font requests). Weights and the
// 'Inter' / 'JetBrains Mono' family names match the previous Google Fonts link
// and globals.css / tailwind.config, so no styling changes are required.
import '@fontsource/inter/latin-300.css'
import '@fontsource/inter/latin-400.css'
import '@fontsource/inter/latin-500.css'
import '@fontsource/inter/latin-600.css'
import '@fontsource/inter/latin-700.css'
import '@fontsource/inter/latin-ext-400.css'
import '@fontsource/inter/latin-ext-500.css'
import '@fontsource/inter/latin-ext-600.css'
import '@fontsource/inter/latin-ext-700.css'
// Cyrillic + Extended Cyrillic: MailShelf is Russian/CIS-facing, so account
// emails, notes, tags and group names legitimately contain Cyrillic. Without
// these subsets the browser silently falls back to a system font for that text.
import '@fontsource/inter/cyrillic-300.css'
import '@fontsource/inter/cyrillic-400.css'
import '@fontsource/inter/cyrillic-500.css'
import '@fontsource/inter/cyrillic-600.css'
import '@fontsource/inter/cyrillic-700.css'
import '@fontsource/inter/cyrillic-ext-400.css'
import '@fontsource/inter/cyrillic-ext-500.css'
import '@fontsource/inter/cyrillic-ext-600.css'
import '@fontsource/inter/cyrillic-ext-700.css'
import '@fontsource/jetbrains-mono/latin-400.css'
import '@fontsource/jetbrains-mono/latin-500.css'
import '@fontsource/jetbrains-mono/cyrillic-400.css'
import '@fontsource/jetbrains-mono/cyrillic-500.css'
import '@fontsource/jetbrains-mono/cyrillic-ext-400.css'
import '@fontsource/jetbrains-mono/cyrillic-ext-500.css'
import './styles/globals.css'

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
)
