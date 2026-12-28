(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

(* Keys stand for immutable payload objects in authenticated manifests.
   Queue encoding, exact Pool receipt checks, and root selection are trusted. *)
Definition names (key : nat) (manifest : list nat) := existsb (Nat.eqb key) manifest.
Definition omitted (predecessor successor : list nat) :=
  filter (fun key => negb (names key successor)) predecessor.

Lemma names_exact key manifest : names key manifest = true <-> In key manifest.
Proof.
  unfold names. rewrite existsb_exists. split.
  - intros [x [Present Equal]]. apply Nat.eqb_eq in Equal. now subst.
  - intro Present. exists key. split; auto using Nat.eqb_refl.
Qed.

Theorem only_discarded_payload_is_nominated old next key :
  In key (omitted old next) <-> In key old /\ ~ In key next.
Proof.
  unfold omitted. rewrite filter_In, Bool.negb_true_iff. split.
  - intros [Old NotNext]. split; auto. intro Next.
    apply names_exact in Next. congruence.
  - intros [Old NotNext]. split; auto. destruct (names key next) eqn:Named; auto.
    exfalso. apply NotNext. now apply names_exact.
Qed.

Definition select_queue (selected fits : bool) (old_queue old next : list nat) :=
  if selected && fits then old_queue ++ omitted old next else old_queue.

Theorem failed_selection_keeps_predecessor_queue fits queue old next :
  select_queue false fits queue old next = queue.
Proof. reflexivity. Qed.

Theorem admitted_selection_carries_all_discarded_payload queue old next key :
  In key old -> ~ In key next -> In key (select_queue true true queue old next).
Proof.
  intros Old Discarded. simpl. apply in_or_app. right.
  now apply only_discarded_payload_is_nominated.
Qed.

Definition releasable key queue still_protected :=
  names key queue && negb (names key still_protected).

Theorem retained_root_still_protects_queued_payload key queue protected :
  In key protected -> releasable key queue protected = false.
Proof.
  intro Held. apply names_exact in Held.
  unfold releasable. rewrite Held. apply andb_false_r.
Qed.

(* Replacement consumes a quiescent predecessor. The namespace and queue
   share one selection; uncertainty revokes permission to run undo. *)
Inductive replacement_outcome := Refused | Selected | Uncertain.

Definition replacement_pair (quiet : bool) (outcome : replacement_outcome)
    (old next : nat * list nat) : option (nat * list nat) :=
  if quiet then
    match outcome with Refused => Some old | Selected => Some next | Uncertain => None end
  else Some old.

Theorem dirty_rollback_keeps_both outcome old next :
  replacement_pair false outcome old next = Some old.
Proof. reflexivity. Qed.

Theorem uncertain_rollback_has_no_undo old next :
  replacement_pair true Uncertain old next = None.
Proof. reflexivity. Qed.

Definition handoff_admitted outcome barrier :=
  match outcome with Selected => barrier | _ => false end.

Theorem no_handoff_without_successful_barrier outcome :
  handoff_admitted outcome false = false.
Proof. now destruct outcome. Qed.

(* Automatic buffered writes own a separate selecting cut. An explicit
   transaction or a manual group cannot lend its undo to the replacement. *)
Inductive predecessor_cut := Quiet | Automatic | CallerOwned.
Record prior_image := { prior_root : nat; prior_queue : list nat; prior_space : nat }.
Definition replacement_base cut (settled : bool) (selected live : prior_image) :=
  match cut with
  | Quiet => Some selected
  | Automatic => if settled then Some live else None
  | CallerOwned => None
  end.
Definition finish_replacement outcome (base candidate : prior_image) :=
  match outcome with Refused => Some base | Selected => Some candidate | Uncertain => None end.

Theorem failed_settlement_never_replaces selected live :
  replacement_base Automatic false selected live = None.
Proof. reflexivity. Qed.
Theorem manual_or_explicit_group_never_lends_undo settled selected live :
  replacement_base CallerOwned settled selected live = None.
Proof. reflexivity. Qed.
Theorem clean_refusal_restores_just_settled_root_queue_and_space old accepted candidate :
  option_map (fun base => finish_replacement Refused base candidate)
    (replacement_base Automatic true old accepted) = Some (Some accepted).
Proof. reflexivity. Qed.
Theorem selected_replacement_revokes_predecessor_undo base candidate :
  finish_replacement Selected base candidate = Some candidate.
Proof. reflexivity. Qed.

(* The complete mirror publisher funds the same dependencies on both legs.
   This is an admission model, not a proof of member receipt recovery. *)
Definition mirror_payload_funded fits left right := fits && left && right.

Theorem mirror_without_either_leg_cannot_install_payload_queue selected fits leg queue old next :
  select_queue selected (mirror_payload_funded fits false leg) queue old next = queue /\
  select_queue selected (mirror_payload_funded fits leg false) queue old next = queue.
Proof. destruct selected, fits, leg; split; reflexivity. Qed.

(* The same dataset ID scopes both the typed root and its reclaim queue. *)
Definition replace_dataset {A : Type} (id : nat) (replacement : A)
    (selected : nat -> A) (at_id : nat) :=
  if Nat.eqb id at_id then replacement else selected at_id.

Theorem rollback_keeps_sibling_root_and_queue {A B : Type} id sibling
    (root : A) (queue : B) old_roots old_queues :
  id <> sibling ->
  replace_dataset id root old_roots sibling = old_roots sibling /\
  replace_dataset id queue old_queues sibling = old_queues sibling.
Proof. intro Other. apply Nat.eqb_neq in Other. unfold replace_dataset. now rewrite Other. Qed.
