(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool String.
Import ListNotations.

(* One working directory and two distinct entries for a single child file.
   No ancestor moves and no other actor changes those entries. A successful
   rename exchanges the occupied slot; it never renames the working directory. *)
Inductive event := Moved | Observed (path : string).

Fixpoint matches (cwd : string) (events : list event) : bool :=
  match events with
  | [] => true
  | Moved :: tail => matches cwd tail
  | Observed path :: tail => String.eqb cwd path && matches cwd tail
  end.

Fixpoint occupied (slot : bool) (events : list event) : bool :=
  match events with
  | [] => slot
  | Moved :: tail => occupied (negb slot) tail
  | Observed _ :: tail => occupied slot tail
  end.

Fixpoint moves events :=
  match events with
  | [] => 0
  | Moved :: tail => S (moves tail)
  | Observed _ :: tail => moves tail
  end.

Theorem stable_observations cwd events : matches cwd events = true <->
  forall path, In (Observed path) events -> path = cwd.
Proof.
  induction events as [|[|got] tail IH]; simpl.
  - split; [intros _ ? []|auto].
  - rewrite IH. split; intros H path; [intros [E|I]; [discriminate|auto]|auto].
  - rewrite andb_true_iff, String.eqb_eq, IH.
    split.
    + intros [-> H] path [E|I]; [now inversion E|auto].
    + intros H; split; [symmetry; apply H; now left|intros path I; apply H; now right].
Qed.

Theorem occupied_after_moves slot events :
  occupied slot events = xorb (Nat.odd (moves events)) slot.
Proof.
  revert slot. induction events as [|[|path] events IH]; intros slot; simpl; auto.
  rewrite IH, Nat.odd_succ, <- Nat.negb_odd. destruct (Nat.odd (moves events)), slot; reflexivity.
Qed.

(* Each round sends a request to the child, performs one checked getcwd,
   then reads the child's success. Moved marks receipt, not the instant the
   rename took effect. Checking the path is order-independent for this race. *)
Fixpoint rounds events :=
  match events with
  | [] => Some 0
  | Observed _ :: Moved :: tail => option_map S (rounds tail)
  | _ => None
  end.

Theorem complete_rounds_count events count : rounds events = Some count -> moves events = count.
Proof.
  revert events count. fix IH 1. intros events count E.
  destruct events as [|[|path] [|[|other] tail]]; try discriminate.
  - now inversion E.
  - cbn in E. destruct (rounds tail) as [n|] eqn:R; try discriminate.
    inversion E; subst. simpl. f_equal. now apply IH.
Qed.

Definition accepts cwd count events final :=
  match rounds events with
  | Some n => (0 <? count)%nat && (n =? count)%nat &&
      matches cwd events && Bool.eqb (occupied false events) final
  | None => false
  end.

Theorem accepts_requires_progress_and_stability cwd count events final :
  accepts cwd count events final = true ->
  0 < count /\ moves events = count /\
  (forall path, In (Observed path) events -> path = cwd) /\
  final = Nat.odd count.
Proof.
  unfold accepts. destruct (rounds events) as [n|] eqn:R; try discriminate.
  intros H. repeat rewrite andb_true_iff in H.
  destruct H as [[[P N] M] F]. apply Nat.ltb_lt in P. apply Nat.eqb_eq in N. subst n.
  apply complete_rounds_count in R. pose proof (proj1 (stable_observations cwd events) M) as Stable.
  apply Bool.eqb_prop in F. rewrite occupied_after_moves, R, xorb_false_r in F.
  auto.
Qed.
