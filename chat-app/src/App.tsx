import { Navigate, Route, Routes } from 'react-router-dom';
import { AppHeader } from './components/AppHeader';
import { SecureAccountPrompt } from './components/SecureAccountPrompt';
import { useMobileChatNav } from './contexts/MobileChatNavContext';
import { AgentsPage } from './pages/AgentsPage';
import { ExplorePublicGroupsPage } from './pages/ExplorePublicGroupsPage';
import { HomePage } from './pages/HomePage';
import { PublicGroupPage } from './pages/PublicGroupPage';
import { SettingsPage } from './pages/SettingsPage';

function App() {
  const { hideAppHeader } = useMobileChatNav();

  return (
    <div className="flex h-screen flex-col bg-secondary-50 dark:bg-secondary-950">
      {!hideAppHeader ? <AppHeader /> : null}
      <Routes>
        <Route path="/" element={<HomePage />} />
        <Route path="/agents" element={<Navigate to="/?view=organizations" replace />} />
        <Route path="/automation" element={<AgentsPage />} />
        <Route path="/settings" element={<SettingsPage />} />
        <Route path="/explore" element={<ExplorePublicGroupsPage />} />
        <Route path="/g/:ref" element={<PublicGroupPage />} />
        <Route path="*" element={<Navigate to="/" replace />} />
      </Routes>
      <SecureAccountPrompt />
    </div>
  );
}

export default App;
