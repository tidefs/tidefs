(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* The in-process FUSE fixture owns the backing store. Detaching the mount
   does not acknowledge the worker's final access to that store. This is
   an ordering model, not a model of successful persistence or liveness. *)
From Stdlib Require Import Bool List PeanoNat.
Import ListNotations.

Inductive event := Unmount | WorkerExit | Join | RemoveStore | ReopenStore | Wait.
Inductive stage := Serving | Stopping | Exited | Joined | Released.
Definition step (p : stage) (e : event) : option stage :=
  match e, p with
  | Wait, _ => Some p
  | Unmount, Serving => Some Stopping
  | WorkerExit, Stopping => Some Exited
  | Join, Exited => Some Joined
  | RemoveStore, Joined | ReopenStore, Joined => Some Released
  | _, _ => None
  end.
Fixpoint run (p : stage) (events : list event) : option stage :=
  match events with
  | nil => Some p
  | cons e rest => match step p e with Some q => run q rest | None => None end
  end.
Lemma release_requires_join p e q :
  (e = RemoveStore \/ e = ReopenStore) -> step p e = Some q -> p = Joined.
Proof. intros [H | H]; subst e; destruct p; simpl; congruence. Qed.
Lemma join_observes_exit p q : step p Join = Some q -> p = Exited /\ q = Joined.
Proof. destruct p; simpl; intuition congruence. Qed.
Lemma waits_are_not_a_join (n : nat) :
  run Stopping (List.repeat Wait n) = Some Stopping.
Proof. induction n; simpl; auto. Qed.
Example detach_then_cleanup_is_not_safe : run Serving (Unmount :: RemoveStore :: nil) = None.
Proof. reflexivity. Qed.
Example joined_reopen : run Serving (Unmount :: WorkerExit :: Join :: ReopenStore :: nil) = Some Released.
Proof. reflexivity. Qed.

(* A remount read used as persistence evidence must start without the previous
   session's cached value. `disk` abstracts the value the reopened store can
   actually return; this does not assert an fsync or crash guarantee. *)
Definition read_after_reopen {A : Type} (p : stage) (disk cache : option A) :=
  match step p ReopenStore with
  | Some _ => match cache with Some x => Some x | None => disk end
  | None => None
  end.
Lemma cold_read_witness {A : Type} p (disk : option A) x :
  read_after_reopen p disk None = Some x <-> p = Joined /\ disk = Some x.
Proof. destruct p; cbv [read_after_reopen step]; intuition congruence. Qed.
Example prior_cache_can_mask_missing_store_value :
  read_after_reopen Joined None (Some 42) = Some 42.
Proof. reflexivity. Qed.

(* The owner checks one mount graph snapshot before requesting any detach.
   A foreign subtree has a first unmanaged edge from an owned mount.
   Other namespaces and mount changes after the snapshot are not modeled. *)
Definition registered (mounts : list nat) id := existsb (Nat.eqb id) mounts.
Definition foreign_child mounts (edge : nat * nat) :=
  registered mounts (fst edge) && negb (registered mounts (snd edge)).
Definition export_mounts graph mounts :=
  if existsb (foreign_child mounts) graph then [] else mounts.

Lemma unmanaged_child_refuses_export_before_any_detach graph mounts parent child :
  In (parent, child) graph -> In parent mounts -> ~ In child mounts ->
  export_mounts graph mounts = [].
Proof.
  intros Hedge Hparent Hchild.
  assert (Hp : registered mounts parent = true).
  { apply existsb_exists. exists parent. split; auto. apply Nat.eqb_refl. }
  assert (Hc : registered mounts child = false).
  { destruct (registered mounts child) eqn:H; auto.
    apply existsb_exists in H as [id [Hin Heq]]. apply Nat.eqb_eq in Heq.
    subst id. contradiction. }
  assert (H : existsb (foreign_child mounts) graph = true).
  { apply existsb_exists. exists (parent, child). split; auto.
    change (registered mounts parent && negb (registered mounts child) = true).
    now rewrite Hp, Hc. }
  unfold export_mounts. now rewrite H.
Qed.

Inductive registered_path := Absent | Original | Replaced | Covered.

Definition path_admitted path :=
  match path with Replaced | Covered => false | _ => true end.

Lemma replacement_refuses_preflight paths :
  In Replaced paths -> forallb path_admitted paths = false.
Proof.
  intros Hin. destruct (forallb path_admitted paths) eqn:H; auto.
  apply forallb_forall with (x := Replaced) in H; auto.
Qed.

Lemma already_detached_path_allows_retry : path_admitted Absent = true.
Proof. reflexivity. Qed.

(* A present mount whose parent chain is occluded must not permit detach of
   any other carrier in the same preflight. *)
Definition detach_after_path_checks paths graph mounts :=
  if forallb path_admitted paths then export_mounts graph mounts else [].

Theorem covered_path_refuses_export_before_any_detach paths graph mounts :
  In Covered paths -> detach_after_path_checks paths graph mounts = [].
Proof.
  intro CoveredPath. unfold detach_after_path_checks.
  destruct (forallb path_admitted paths) eqn:Admitted; [| reflexivity].
  apply forallb_forall with (x := Covered) in Admitted; [discriminate | exact CoveredPath].
Qed.

Print Assumptions covered_path_refuses_export_before_any_detach.

(* A direct primary requires a visible path for an explicit export. Managed
   carriers can already be detached and are still joined during shutdown. *)
Definition detach_after_direct_primary_check primary paths graph mounts :=
  match primary with
  | None | Some Original => detach_after_path_checks paths graph mounts
  | _ => []
  end.

Theorem detached_direct_primary_refuses_export_before_any_detach paths graph mounts :
  detach_after_direct_primary_check (Some Absent) paths graph mounts = [].
Proof. reflexivity. Qed.

Print Assumptions detached_direct_primary_refuses_export_before_any_detach.

(* The parsed mount table gives a unique ID to each mount. `covers_path`
   abstracts equality or a prefix at a path-component boundary. A Linux
   namespace root may point to itself, but is still the target's parent,
   not a sibling that intercepts pathname lookup. *)
Definition interfering_sibling target parent candidate candidate_parent covers_path :=
  Nat.eqb candidate_parent parent &&
  negb (Nat.eqb candidate target) &&
  negb (Nat.eqb candidate parent) && covers_path.

Theorem own_parent_is_not_a_cover target parent parent_parent covers_path :
  interfering_sibling target parent parent parent_parent covers_path = false.
Proof.
  unfold interfering_sibling. rewrite Nat.eqb_refl.
  destruct (Nat.eqb parent_parent parent), (Nat.eqb parent target); reflexivity.
Qed.

Theorem separate_sibling_still_covers target parent candidate :
  candidate <> target -> candidate <> parent ->
  interfering_sibling target parent candidate parent true = true.
Proof.
  intros Htarget Hparent. unfold interfering_sibling.
  apply Nat.eqb_neq in Htarget. apply Nat.eqb_neq in Hparent.
  now rewrite Nat.eqb_refl, Htarget, Hparent.
Qed.

Print Assumptions own_parent_is_not_a_cover.
Print Assumptions separate_sibling_still_covers.

(* One more receive on the same connection can distinguish Linux closing
   the processing queue during unmount from an explicit negotiated abort.
   This models the device result, independently of filesystem close and
   the requirements for clean label export. *)
Inductive carrier_receive := DeviceGone | ConnectionAborted | OtherResult.

Definition clean_carrier_exit first (confirmation : option carrier_receive) :=
  match first, confirmation with
  | DeviceGone, _ | ConnectionAborted, Some DeviceGone => true
  | _, _ => false
  end.

Theorem connection_abort_requires_device_gone_confirmation observation :
  clean_carrier_exit ConnectionAborted observation = true -> observation = Some DeviceGone.
Proof. destruct observation as [[] | ]; simpl; congruence. Qed.

Print Assumptions connection_abort_requires_device_gone_confirmation.
