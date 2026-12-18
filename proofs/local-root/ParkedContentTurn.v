(* The original turn owns the tentative index until completion or fencing. *)
From Stdlib Require Import Arith Bool.

Inductive State := Open | Posted (turn : nat) | Sealed | Reopen.
Inductive Worker := Pending | Verified | Failed.
Definition ordinary s :=
  match s with Open | Sealed => true | Posted _ | Reopen => false end.
Definition finish s who w :=
  match s with
  | Posted holder =>
      if Nat.eqb holder who then
        match w with Pending => s | Verified => Sealed | Failed => Reopen end
      else s
  | _ => s
  end.

Theorem no_tentative_access : forall holder who w,
  ordinary (finish (Posted holder) who w) = true -> who = holder /\ w = Verified.
Proof.
  intros holder who w H. simpl in H.
  destruct (Nat.eqb holder who) eqn:E; [apply Nat.eqb_eq in E | discriminate].
  destruct w; try discriminate; auto.
Qed.

Theorem failure_reopens_without_admitting_ordinary_work : forall holder,
  finish (Posted holder) holder Failed = Reopen /\ ordinary Reopen = false.
Proof. intros. simpl. rewrite Nat.eqb_refl. auto. Qed.
