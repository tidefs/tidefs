(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.

(* One verified member, continuously held under exclusive local custody
   across admission and publication. The selected root and its protected
   mode are recovered together. Journal identity represents the exact
   enrollment, not merely the existence of a pathname or a running voter. *)
Record enrollment := Enrollment {
  pool : nat; dataset : nat; slot : nat; journal : nat; seed : nat
}.
Definition same e f :=
  (pool e =? pool f) && (dataset e =? dataset f) && (slot e =? slot f) &&
  (journal e =? journal f) && (seed e =? seed f).
Lemma same_exact e f : same e f = true <-> e = f.
Proof.
  unfold same. repeat rewrite andb_true_iff. repeat rewrite Nat.eqb_eq.
  destruct e, f; simpl. split.
  - intros [[[[? ?] ?] ?] ?]; subst; reflexivity.
  - intro E; inversion E; auto.
Qed.

Inductive mode := Ordinary | Bound (as_enrolled : enrollment).
Definition bind current exact_seed fresh_journal e :=
  match current with
  | Ordinary => if exact_seed && fresh_journal then Some (Bound e) else None
  | Bound _ => None
  end.
Definition ordinary verified current :=
  if verified : bool then match current with Ordinary => true | Bound _ => false end else false.
Definition open_voter verified current (recovered_journal : option enrollment) :=
  if verified : bool then
    match current, recovered_journal with
    | Bound e, Some f => same e f
    | _, _ => false
    end
  else false.

Theorem no_local_writer_after_binding e verified : ordinary verified (Bound e) = false.
Proof. now destruct verified. Qed.
Theorem no_missing_or_wrong_journal verified current j :
  open_voter verified current j = true <->
  verified = true /\ exists e, current = Bound e /\ j = Some e.
Proof.
  split.
  - destruct verified; [|discriminate]. destruct current; [discriminate|].
    destruct j; [|discriminate]. simpl. rewrite same_exact.
    intros ->. split; [reflexivity|]. eexists; split; reflexivity.
  - intros (-> & e & -> & ->). simpl. now rewrite same_exact.
Qed.
Theorem binding_requires_fresh_verified_seed current checked fresh e :
  bind current checked fresh e = Some (Bound e) <->
  current = Ordinary /\ checked = true /\ fresh = true.
Proof. destruct current, checked, fresh; simpl; intuition discriminate. Qed.

(* Creation is acknowledged only after the new root is durable and verified.
   An unacknowledged cut may leave an unbound member, but its orphan journal
   cannot admit a voter. An ambiguous member supplies neither authority. *)
Definition torn_selection durable e :=
  if durable : bool then Bound e else Ordinary.
Theorem binding_cut durable verified e :
  ordinary verified (torn_selection durable e) = true ->
  open_voter verified (torn_selection durable e) (Some e) = false.
Proof. destruct verified, durable; simpl; intuition discriminate. Qed.

Theorem no_ordinary_writer_on_uncertain_selection current : ordinary false current = false.
Proof. reflexivity. Qed.
