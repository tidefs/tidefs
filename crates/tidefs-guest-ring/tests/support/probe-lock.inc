matches!((stage, result), (LockStage::Mounted, Err(tidefs_local_member::Error::MemberBusy)) | (LockStage::AfterShutdown, Ok(_)))
