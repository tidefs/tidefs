(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Lia.
Import ListNotations.

(* One Pool writer materializes already-admitted file versions. An item
   denotes the exact file identity and its charged preparation bytes. The
   first unsupported or over-budget candidate ends the group; ordinary
   per-file writeback handles it. No model transition acknowledges close
   or fsync: sealing verifies immutable placement, not a filesystem root. *)
Section Group.
Context {version : Type}.
Definition item := (version * nat)%type.

Fixpoint select (count credit : nat) (pending : list item) : list item :=
  match count, pending with
  | S remaining, x :: xs =>
      if snd x <=? credit
      then x :: select remaining (credit - snd x) xs
      else []
  | _, _ => []
  end.

Definition charge (xs : list item) := fold_right (fun x n => snd x + n) 0 xs.

Theorem selection_is_bounded count credit pending :
  length (select count credit pending) <= count /\
  charge (select count credit pending) <= credit.
Proof.
  revert credit pending. induction count; intros credit [|x xs]; cbn;
    try (split; lia).
  destruct (snd x <=? credit) eqn:E; cbn; try (split; lia).
  apply Nat.leb_le in E.
  destruct (IHcount (credit - snd x) xs) as [Length Charge].
  split.
  - exact (proj1 (Nat.succ_le_mono _ _) Length).
  - change (snd x + charge (select count (credit - snd x) xs) <= credit).
    apply (Nat.le_trans _ (snd x + (credit - snd x))).
    + now apply Nat.add_le_mono_l.
    + rewrite Nat.add_comm, Nat.sub_add by exact E. apply Nat.le_refl.
Qed.

Theorem selection_is_prefix count credit pending :
  exists rest, select count credit pending ++ rest = pending.
Proof.
  revert credit pending. induction count; intros credit [|x xs]; cbn;
    try (eexists; reflexivity).
  destruct (snd x <=? credit); cbn.
  - destruct (IHcount (credit - snd x) xs) as [rest H].
    exists rest. now rewrite H.
  - exists (x :: xs). reflexivity.
Qed.

(* A successful placement returns exact readback for every selected leaf
   and terminal parent, under uninterrupted Pool custody. A failure grants
   no retirement authority. Physical orphan cleanup is independent. *)
Definition exact_seal (selected observed : list item) :=
  forall x, In x selected -> In x observed.

Definition publishable (selected observed : list item)
    (sealed : option (exact_seal selected observed)) : list item :=
  match sealed with Some _ => selected | None => [] end.

Theorem failed_seal_keeps_every_overlay selected observed :
  publishable selected observed None = [].
Proof. reflexivity. Qed.

Theorem completed_version_was_selected_and_observed selected observed seal x :
  In x (publishable selected observed seal) -> In x selected /\ In x observed.
Proof. destruct seal as [Checked|]; cbn; [auto|contradiction]. Qed.
(* Pool reservations are separate from the byte budget used by select.
   The same completed identities that retire overlays release their Pool
   claims. Claims for unrelated or still-buffered versions stay with them. *)
Variable version_eq : forall x y : version, {x = y} + {x <> y}.

Definition remaining_claims (retired : list item) (open_claims : list item) :=
  filter (fun c => if in_dec version_eq (fst c) (map fst retired)
                   then false else true) open_claims.

Theorem remaining_claim_identity retired claims c :
  In c (remaining_claims retired claims) <->
    In c claims /\ ~ In (fst c) (map fst retired).
Proof.
  unfold remaining_claims. rewrite filter_In.
  destruct (in_dec version_eq (fst c) (map fst retired)); intuition discriminate.
Qed.

Theorem refused_group_keeps_pool_claims selected observed claims :
  remaining_claims (publishable selected observed None) claims = claims.
Proof.
  change (remaining_claims [] claims = claims).
  unfold remaining_claims.
  induction claims as [|c rest IH]; simpl; [reflexivity|].
  now f_equal.
Qed.

End Group.
