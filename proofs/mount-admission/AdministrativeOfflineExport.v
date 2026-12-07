(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* One serialized mounted owner. "quiet" includes upper-layer mutations and
   writeback. "queue_current" means the exact reclaim obligations are already
   represented in receipt authority; "synced" is the existing Pool barrier,
   including a check of that authority. No claim about media or label I/O. *)
Inductive close_path := FullCommit | SyncOnly | SyncRetainingReclaim.
Definition select_close (underwidth quiet : bool) : close_path :=
  if quiet then if underwidth then SyncRetainingReclaim else SyncOnly
  else FullCommit.

Definition success path queue_current synced full_commit drained :=
  match path with
  | FullCommit => full_commit && drained
  | SyncOnly => synced && drained
  | SyncRetainingReclaim => queue_current && synced
  end%bool.

Theorem mutations_still_require_the_full_commit : forall underwidth,
  select_close underwidth false = FullCommit.
Proof. reflexivity. Qed.

Theorem clean_underwidth_close_keeps_reclaim : forall drained,
  select_close true true = SyncRetainingReclaim /\
  success (select_close true true) true true false drained = true.
Proof. auto. Qed.

Theorem clean_underwidth_close_requires_current_queue_and_barrier :
  forall queue_current synced full_commit drained,
  success (select_close true true) queue_current synced full_commit drained = true ->
  queue_current = true /\ synced = true.
Proof. destruct queue_current, synced; simpl; congruence || auto. Qed.

Theorem healthy_close_keeps_its_drain : forall quiet queue_current synced full_commit,
  success (select_close false quiet) queue_current synced full_commit false = false.
Proof. destruct quiet, synced, full_commit; reflexivity. Qed.

(* Presence and operational state are different projections of the same live
   topology. Administrative offline does not turn a present member into a
   physically missing member. Unknown operational state is not guessed. *)
Inductive operational_state := Online | Degraded | Offline | Faulted | Removed.
Definition member_status (present : bool) (state : option operational_state) :=
  (present, state).

Theorem present_member_transition_is_visible :
  member_status true (Some Offline) <> member_status true (Some Online) /\
  fst (member_status true (Some Offline)) = fst (member_status true (Some Online)) /\
  snd (member_status false None) = None.
Proof. split; [discriminate | auto]. Qed.

Print Assumptions mutations_still_require_the_full_commit.
Print Assumptions clean_underwidth_close_keeps_reclaim.
Print Assumptions clean_underwidth_close_requires_current_queue_and_barrier.
Print Assumptions healthy_close_keeps_its_drain.
Print Assumptions present_member_transition_is_visible.

(* On fresh open the selected committed namespace is authoritative. Orphan
   maintenance may change it only with mutation authority and full placement
   width. Deferral leaves both the selected namespace and the orphan record
   untouched; it never counts as a successful cleanup. *)
Definition recover_orphans (may_mutate width : bool) (pending : nat) : nat :=
  if andb may_mutate width then 0 else pending.

Theorem no_orphan_retirement_without_width : forall may_mutate pending,
  recover_orphans may_mutate false pending = pending.
Proof. destruct may_mutate; reflexivity. Qed.

Theorem a_fresh_writable_full_width_open_can_retry : forall pending,
  recover_orphans true true (recover_orphans true false pending) =
  recover_orphans true true pending.
Proof. reflexivity. Qed.

Print Assumptions no_orphan_retirement_without_width.
Print Assumptions a_fresh_writable_full_width_open_can_retry.
