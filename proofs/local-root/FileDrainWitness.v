(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive row := Waiting (revision version : nat) | Joined (version : nat).
Definition observed (r : row) (claim : option nat) (version : nat) :=
  match r, claim with
  | Waiting original v, Some current => (original =? current) && (v =? version)
  | Joined v, None => v =? version
  | _, _ => false
  end.

Theorem no_missing_waiting claim version live : observed (Waiting claim version) None live = false.
Proof. reflexivity. Qed.

Theorem no_replacement claim other version live :
  observed (Waiting claim version) (Some other) live = true -> claim = other.
Proof. simpl. rewrite andb_true_iff, Nat.eqb_eq. intuition. Qed.

(* Installing a row spends its placement. Only the drain still holding
   the duty at destruction must leave work for the management thread.
   Returning work to a paid open group does not make it durable. *)
Inductive duty := Unstarted | Owed | OpenGroup | Publisher | Verified.
Inductive evidence := Interrupted | Paid (import dataset epoch : nat) (root : bool)
  | Posted (dataset epoch : nat) | Finished (dataset through : nat).
Definition transfer (pool ds group : nat) (e : evidence) :=
  match e with
  | Interrupted => Owed
  | Paid i d g r => if (pool =? i) && (ds =? d) && (group =? g) && r
                    then OpenGroup else Owed
  | Posted d g => if (ds =? d) && (group =? g) then Publisher else Owed
  | Finished d g => if (ds =? d) && (group <=? g) then Verified else Owed
  end.

Theorem abandon_after_join pool ds group : transfer pool ds group Interrupted = Owed.
Proof. reflexivity. Qed.

Theorem accepted_is_still_volatile pool ds group :
  transfer pool ds group (Paid pool ds group true) = OpenGroup.
Proof. unfold transfer. rewrite !Nat.eqb_refl. reflexivity. Qed.

Theorem only_same_funded_group pool ds group i d g r :
  transfer pool ds group (Paid i d g r) <> Owed ->
  pool = i /\ ds = d /\ group = g /\ r = true.
Proof.
  unfold transfer. destruct ((pool =? i) && (ds =? d) && (group =? g) && r) eqn:E.
  - rewrite !andb_true_iff, !Nat.eqb_eq in E. intuition.
  - intuition.
Qed.

Theorem only_covering_barrier pool ds group e :
  transfer pool ds group e = Verified ->
  exists g, e = Finished ds g /\ group <= g.
Proof.
  destruct e as [|i d g r|d g|d g]; simpl; try discriminate.
  - destruct ((pool =? i) && (ds =? d) && (group =? g) && r); discriminate.
  - destruct ((ds =? d) && (group =? g)); discriminate.
  - destruct ((ds =? d) && (group <=? g)) eqn:E; try discriminate.
    rewrite andb_true_iff, Nat.eqb_eq, Nat.leb_le in E.
    destruct E as [-> H]. exists g. auto.
Qed.

(* The executor must possess the same dataset turn as the active drain. *)
Definition allowed (active offered : option nat) :=
  match active, offered with
  | None, _ => true
  | Some expected, Some actual => expected =? actual
  | Some _, None => false
  end.

Theorem no_unowned_edit ticket : allowed (Some ticket) None = false.
Proof. reflexivity. Qed.

Theorem exact_drain_edit ticket : allowed (Some ticket) (Some ticket) = true.
Proof. apply Nat.eqb_refl. Qed.

(* An exact placement can be bound or settled as obsolete. A failed bind
   never turns the spent placement into another attempt at the old price. *)
Inductive settlement := Refused | Obsolete | Bound | Lost.
Definition may_retry_old result := match result with Refused => true | _ => false end.
Theorem failed_binding_is_not_refusal : may_retry_old Lost = false.
Proof. reflexivity. Qed.
