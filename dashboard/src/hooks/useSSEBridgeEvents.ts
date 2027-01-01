import { useEffect } from 'react'

interface FederationSyncDetail {
  peer?: string
  count?: number
}

interface UseSSEBridgeEventsOptions {
  notify: (msg: string, type?: 'info' | 'error', guild?: string) => void
}

export function useSSEBridgeEvents({ notify }: UseSSEBridgeEventsOptions) {
  useEffect(() => {
    const handleFederationSync = (e: Event) => {
      const data = (e as CustomEvent<FederationSyncDetail>).detail
      const peer = data?.peer || 'peer'
      const count = data?.count || 0
      notify(
        `Federation sync completed with ${peer}. Synchronized ${count} knowledge nodes.`,
        'info',
        'P2P Federation'
      )
    }

    window.addEventListener('nexus_event_federation_sync', handleFederationSync)
    return () => {
      window.removeEventListener(
        'nexus_event_federation_sync',
        handleFederationSync
      )
    }
  }, [notify])
}
