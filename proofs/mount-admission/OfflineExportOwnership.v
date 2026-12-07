(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One Pool. Directory-lock held over import-lock record inspection and
   replacement. Live means the recorded process is still alive; its token is
   retained from admission through carrier close or offline operation. Models cooperating runtimes
   in one lock namespace, not identity across Linux PID namespaces or hosts. *)
Inductive owner := Free | Stale | Mounted | OfflineAdmin.
Inductive action := AdmitMount | AdmitOfflineAdmin | CloseMount | FinishOfflineAdmin.
Inductive transition : owner -> action -> owner -> Prop :=
| MountFree : transition Free AdmitMount Mounted
| MountStale : transition Stale AdmitMount Mounted
| AdminFree : transition Free AdmitOfflineAdmin OfflineAdmin
| AdminStale : transition Stale AdmitOfflineAdmin OfflineAdmin
| CloseCarrier : transition Mounted CloseMount Free
| AdminRelease : transition OfflineAdmin FinishOfflineAdmin Free.

Theorem no_offline_export_of_live_mount : forall a q,
  transition Mounted a q -> a = CloseMount /\ q = Free.
Proof. intros a q H; inversion H; auto. Qed.
Theorem offline_export_excludes_import : forall a q,
  transition OfflineAdmin a q -> a = FinishOfflineAdmin /\ q = Free.
Proof. intros a q H; inversion H; auto. Qed.
Theorem stale_record_is_not_live_authority :
  transition Stale AdmitOfflineAdmin OfflineAdmin.
Proof. constructor. Qed.
Print Assumptions no_offline_export_of_live_mount.
Print Assumptions offline_export_excludes_import.
Print Assumptions stale_record_is_not_live_authority.
