(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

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
   A private edit never issues a drain. Once a placement has been
   spent, an open group's grant is no longer a handoff. *)
Inductive duty := Owed | Publisher | Verified.
Inductive evidence := Interrupted | Posted (dataset epoch : nat) | Finished (dataset through : nat).
Definition transfer (ds group : nat) (e : evidence) :=
  match e with
  | Interrupted => Owed
  | Posted d g => if (ds =? d) && (group =? g) then Publisher else Owed
  | Finished d g => if (ds =? d) && (group <=? g) then Verified else Owed
  end.

Theorem abandon_after_join ds group : transfer ds group Interrupted = Owed.
Proof. reflexivity. Qed.

Theorem only_same_publisher ds group d g :
  transfer ds group (Posted d g) <> Owed -> ds = d /\ group = g.
Proof.
  unfold transfer. destruct ((ds =? d) && (group =? g)) eqn:E.
  - rewrite andb_true_iff, !Nat.eqb_eq in E. intuition.
  - intuition.
Qed.

Theorem only_covering_barrier ds group e :
  transfer ds group e = Verified ->
  exists g, e = Finished ds g /\ group <= g.
Proof.
  destruct e as [|d g|d g]; simpl; try discriminate.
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

(* Decide the reply requirement before touching open bodies. Birth means
   absent in the common undo base, not simply a dirty or cached inode. *)
Module OpenEdits.
Record debt := Debt { birth : bool; debit : bool; version : nat }.
Definition covered d := birth d && debit d.
Inductive route := KeepOpen | NeedRoot.
Definition decide (ordinary paid room : bool) (live : list debt) :=
  if ordinary && paid && room && forallb covered live then KeepOpen else NeedRoot.
Theorem private_requires_each o p r live : decide o p r live = KeepOpen ->
  o = true /\ p = true /\ r = true /\
  forall d, In d live -> birth d = true /\ debit d = true.
Proof.
  unfold decide. destruct (o && p && r && forallb covered live) eqn:E; try discriminate.
  repeat rewrite andb_true_iff in E. destruct E as [[[A B] C] D].
  intros _. split; [exact A|]. split; [exact B|]. split; [exact C|].
  intros d H. apply andb_true_iff. exact (proj1 (forallb_forall covered live) D d H).
Qed.
Definition stage (path : route) (live : list debt) :=
  match path with KeepOpen => (live, nil) | NeedRoot => (nil, live) end.
Theorem private_keeps_close_debt o p r live : decide o p r live = KeepOpen ->
  stage (decide o p r live) live = (live, nil).
Proof. intros ->. reflexivity. Qed.
Theorem cannot_skip_older o p r live d : In d live -> birth d = false ->
  stage (decide o p r live) live = (nil, live).
Proof.
  intros H B. destruct (decide o p r live) eqn:E; [|reflexivity].
  destruct (private_requires_each o p r live E) as [_ [_ [_ D]]].
  destruct (D d H) as [A _]. congruence.
Qed.
End OpenEdits.
