(matches!(budget, ControlBudget::Runtime) && matches!(f.cmd, Cmd::GetFeatures)).then_some(DEVICE)
