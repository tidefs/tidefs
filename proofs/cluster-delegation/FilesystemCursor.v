(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import PoolApply.
Import ListNotations.

(* The member stores one fixed-size cursor. A digest collision is outside
   this model. Recovery derives its expected cursor from the durable log;
   a different successful history at the same ordinal cannot admit it. *)
Section Cursor.
Variable digest : list stamp -> nat.
Hypothesis digest_exact : forall a b, digest a = digest b -> a = b.

Record cursor := Cursor { count : nat; root : nat; history : nat }.
Definition select seed xs := Cursor (length xs) (root_of seed xs) (digest xs).
Definition same x y := (count x =? count y) && (root x =? root y) && (history x =? history y).
Definition verify seed c committed :=
  let n := count c in
  (n <=? length committed) && same c (select seed (firstn n committed)).

Theorem cursor_checks_exact_prefix seed xs committed :
  verify seed (select seed xs) committed = true <->
  exists suffix, committed = xs ++ suffix.
Proof.
  unfold verify, select, same; simpl. repeat rewrite andb_true_iff.
  repeat rewrite Nat.eqb_eq. rewrite Nat.leb_le. split.
  - intros [_ [[_ _] H]]. apply digest_exact in H.
    exists (skipn (length xs) committed). rewrite H at 1. symmetry. apply firstn_skipn.
  - intros (suffix & ->). rewrite firstn_app, firstn_all, Nat.sub_diag. simpl.
    rewrite app_nil_r, app_length. repeat split. apply Nat.le_add_r.
Qed.

Theorem valid_cursor_has_committed_namespace seed c committed :
  verify seed c committed = true ->
  root c = root_of seed (firstn (count c) committed) /\ count c <= length committed.
Proof.
  unfold verify, same, select; simpl. repeat rewrite andb_true_iff.
  rewrite Nat.leb_le. repeat rewrite Nat.eqb_eq. tauto.
Qed.

Theorem published_cursor_skips_its_rename seed xs x rest :
  let full := xs ++ x :: rest in
  verify seed (select seed (xs ++ [x])) full = true /\
  skipn (count (select seed (xs ++ [x]))) full = rest.
Proof.
  cbn beta zeta. assert (E : xs ++ x :: rest = (xs ++ [x]) ++ rest).
  { now rewrite <- app_assoc. }
  rewrite E. split.
  - apply cursor_checks_exact_prefix. now exists rest.
  - simpl. rewrite skipn_app, skipn_all, Nat.sub_diag. reflexivity.
Qed.
End Cursor.

(* The cold voter computes the same logical step for an already selected
   journal entry without repeating member I/O. The full state includes the
   exact prior request results and reservation transitions, not only a root. *)
Section Projection.
Context {State Entry : Type}.
Variable step : State -> Entry -> option State.
Fixpoint project (s : State) (entries : list Entry) : option State :=
  match entries with
  | [] => Some s
  | e :: tail => match step s e with Some s' => project s' tail | None => None end
  end.

Theorem resume_verified_prefix_preserves_outcomes genesis prefix at_prefix suffix :
  project genesis prefix = Some at_prefix ->
  project genesis (prefix ++ suffix) = project at_prefix suffix.
Proof.
  revert genesis. induction prefix as [|e tail IH]; intros genesis H; simpl in *.
  - now injection H as ->.
  - destruct (step genesis e) as [s'|] eqn:E; [now apply IH|discriminate].
Qed.
End Projection.
