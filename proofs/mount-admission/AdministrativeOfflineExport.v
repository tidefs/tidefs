(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* One serialized mounted owner. "quiet" includes upper-layer mutations and
   writeback. "queue_current" means the exact reclaim obligations are already
   represented in receipt authority; "synced" is the existing Pool barrier,
   including a check of that authority. No claim about media or label I/O. *)
Inductive close_path := FullCommit | SyncOnly | SyncRetainingReclaim.

(* Label authorization is independent of the raw-format fence. A guarded
   identity never permits the legacy label mutation, even when discovery
   labels or an export override would otherwise authorize it. *)
Definition may_mutate_legacy_labels label_authority raw_allows :=
  (label_authority && raw_allows)%bool.

Theorem guarded_raw_identity_overrides_label_authority label_authority :
  may_mutate_legacy_labels label_authority false = false.
Proof. destruct label_authority; reflexivity. Qed.

Print Assumptions guarded_raw_identity_overrides_label_authority.

(* A recognizable orphan guard is refusal evidence, not an authenticated
   guard or a legacy format identity. *)
Definition raw_permits_label_mutation guarded header_blank orphan_guard :=
  (negb guarded && negb (header_blank && orphan_guard))%bool.

Theorem orphan_guard_overrides_legacy_label_authority guarded label_authority :
  may_mutate_legacy_labels label_authority (raw_permits_label_mutation guarded true true) = false.
Proof. destruct guarded, label_authority; reflexivity. Qed.

Print Assumptions orphan_guard_overrides_legacy_label_authority.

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

Require Import Bool PeanoNat.

(* The durable predecessor's error counter can lag live observations from
   a refused readmission. Neither a counter difference nor its acceptance
   changes the required topology identity, health state, or payload checks.
   Successor readback instead compares exactly what was published. *)
Definition accepts_predecessor (exact_topology_and_state : bool)
    (recorded observed : nat) : bool :=
  andb exact_topology_and_state (Nat.leb recorded observed).

Definition may_readmit exact_topology_and_state recorded observed all_payloads : bool :=
  andb (accepts_predecessor exact_topology_and_state recorded observed) all_payloads.

Definition verifies_successor exact_topology_and_state written reread : bool :=
  andb exact_topology_and_state (Nat.eqb written reread).

Theorem lagging_predecessor_counter_allows_verified_retry recorded observed :
  recorded <= observed -> may_readmit true recorded observed true = true.
Proof. intro H. unfold may_readmit, accepts_predecessor. simpl.
  apply Nat.leb_le in H. now rewrite H. Qed.

Theorem readmission_still_requires_exact_state_and_payloads
    exact_topology_and_state recorded observed all_payloads :
  may_readmit exact_topology_and_state recorded observed all_payloads = true ->
  exact_topology_and_state = true /\ recorded <= observed /\ all_payloads = true.
Proof. unfold may_readmit, accepts_predecessor.
  repeat rewrite andb_true_iff. rewrite Nat.leb_le. tauto. Qed.

Theorem successor_requires_exact_written_counter exact_topology_and_state written reread :
  verifies_successor exact_topology_and_state written reread = true ->
  exact_topology_and_state = true /\ written = reread.
Proof. destruct exact_topology_and_state; simpl; try discriminate.
  intro H. apply Nat.eqb_eq in H. auto. Qed.

Print Assumptions lagging_predecessor_counter_allows_verified_retry.
Print Assumptions readmission_still_requires_exact_state_and_payloads.
Print Assumptions successor_requires_exact_written_counter.
