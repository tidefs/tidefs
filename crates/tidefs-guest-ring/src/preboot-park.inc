self.owned && self.protocol && !self.device && matches!(cmd, Cmd::Call | Cmd::ErrFd)
