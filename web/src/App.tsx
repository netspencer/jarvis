import React from 'react';
import { Control } from './Control';
import { Display } from './Display';

export const App: React.FC = () => {
  const path = window.location.pathname;
  if (path === '/display' || path.startsWith('/display/')) {
    return <Display />;
  }
  return <Control />;
};

export default App;
