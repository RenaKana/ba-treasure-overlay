import React from 'react';
import ReactDOM from 'react-dom/client';
import DesktopApp from './desktop/DesktopApp.tsx';

// eslint-disable-next-line @typescript-eslint/no-non-null-assertion
ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <DesktopApp />
  </React.StrictMode>,
);
