import { useRenderer } from '@opentui/react'
import { useEffect, useState } from 'react'

import { fpsLabel } from '../rendering/labels'
import { theme } from '../rendering/theme'

const FPS_POLL_MS = 1000

export function Fps() {
  const renderer = useRenderer()
  const [fps, setFps] = useState(0)

  useEffect(() => {
    let frames = renderer.getStats().frameCount
    const timer = setInterval(() => {
      const stats = renderer.getStats()
      const next = stats.frameCount === frames ? 0 : stats.fps
      frames = stats.frameCount
      setFps((current) => (current === next ? current : next))
    }, FPS_POLL_MS)
    return () => {
      clearInterval(timer)
    }
  }, [renderer])

  return (
    <box
      style={{
        backgroundColor: theme.canvas,
        height: 1,
        position: 'absolute',
        right: 1,
        top: 0,
      }}
    >
      <text fg={theme.textFaint}>{fpsLabel(fps)}</text>
    </box>
  )
}
