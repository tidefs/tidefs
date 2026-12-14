(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool.
Local Open Scope N_scope.
(* Positive-length, in-bounds request on one regular file. A successful
   admission is not a promise that range alignment, quota or storage allow it. *)
Inductive operation := Allocate | Reserve | Punch | Zero | ZeroKeep | Collapse | Insert.
Definition word op : N := match op with
| Allocate => 0 | Reserve => 1 | Punch => 3 | Zero => 16 | ZeroKeep => 17
| Collapse => 8 | Insert => 32 end.
Definition decode (n:N) := match n with
| 0 => Some Allocate | 1 => Some Reserve | 3 => Some Punch | 16 => Some Zero
| 17 => Some ZeroKeep | 8 => Some Collapse | 32 => Some Insert | _ => None end.
Definition fuse_op op := match op with Collapse | Insert => false | _ => true end.
Definition admit (fuse writable:bool) n := match decode n with
| Some op => if writable && (negb fuse || fuse_op op) then Some op else None
| None => None end.
Lemma decode_exact n op : decode n = Some op <-> n = word op.
Proof. split.
 - unfold decode. repeat match goal with |- context [match ?v with _ => _ end] => destruct v end;
     intro H; inversion H; reflexivity.
 - intro H. subst n. destruct op; reflexivity.
Qed.
Lemma admit_exact f w n op : admit f w n = Some op <->
  n = word op /\ w = true /\ (f = false \/ fuse_op op = true).
Proof. unfold admit. destruct (decode n) as [x|] eqn:H.
 - apply decode_exact in H. subst n. destruct x, op, f, w; simpl; intuition congruence.
 - split; [discriminate|]. intros [E _]; apply decode_exact in E; congruence.
Qed.
Definition apply_if_admitted {S:Type} (update:operation -> S -> S) f w n (s:S) :=
  match admit f w n with Some op => update op s | None => s end.
Lemma refusal_preserves_state S update f w n (s:S) : admit f w n = None ->
  apply_if_admitted update f w n s = s.
Proof. unfold apply_if_admitted; intros ->; reflexivity. Qed.

(* begin_mutation clears the per-operation write marker and saves the live
   state only when opening a group. Until capacity is acquired, neither the
   live view nor an older group's rollback baseline has been changed. *)
Section Reservation.
Variable View : Type.
Record group := Group { live : View; baseline : option View; marked : bool }.
Definition begin_range g := Group (live g)
  (match baseline g with None => Some (live g) | prior => prior end) false.
Definition cancel_range opened previous_marker g := Group (live g)
  (if opened : bool then None else baseline g) previous_marker.
Lemma capacity_refusal_preserves_group g :
  cancel_range (match baseline g with None => true | Some _ => false end)
    (marked g) (begin_range g) = g.
Proof. destruct g as [v [old|] m]; reflexivity. Qed.
End Reservation.

Section AllocationTimes.
Record file_times := Times { atime : N; mtime : N; ctime : N }.

(* Both ordinary allocation modes update the write timestamps after the
   allocation returns success, regardless of whether it changes EOF. *)
Definition allocation_times op succeeded now prior :=
  match op, succeeded with
  | Allocate, true | Reserve, true => Times (atime prior) now now
  | _, _ => prior
  end.

Lemma successful_reservation_uses_allocation_times now prior :
  allocation_times Reserve true now prior = allocation_times Allocate true now prior /\
  allocation_times Reserve true now prior = Times (atime prior) now now.
Proof. split; reflexivity. Qed.

Lemma refused_allocation_preserves_times op now prior :
  allocation_times op false now prior = prior.
Proof. now destruct op. Qed.
End AllocationTimes.
