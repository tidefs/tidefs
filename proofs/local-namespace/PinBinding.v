(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Inductive binding := Reject | Linked | InspectDetached.
(* Some bool: the verified inode table contains a placement. Equality compares
   the whole placement, not a byte offset. None denotes verified absence. *)
Definition classify (found:option bool) writer := match found with
 | Some true => Linked | Some false => Reject
 | None => if writer:bool then InspectDetached else Reject end.
(* An outer None is a verification failure, never an empty inode table. *)
Definition observe (table:option (option bool)) writer := match table with
 | Some found => classify found writer | None => Reject end.
Theorem linked_exact table w : observe table w=Linked <-> table=Some(Some true).
Proof. destruct table as [[[|]|]|],w;cbn;intuition congruence. Qed.
Theorem detached_exact table w : observe table w=InspectDetached <-> table=Some None /\ w=true.
Proof. destruct table as [[[|]|]|],w;cbn;intuition congruence. Qed.
Theorem fault_not_unlink w : observe None w=Reject /\ observe (Some(Some false)) w=Reject.
Proof. auto. Qed.
