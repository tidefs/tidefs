(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia.
Require Resize Row.
Import ListNotations.
Definition entry r : Resize.entry := (N.to_nat (Row.ordinal r), N.to_nat (Row.payload_len r)).
Definition entries := map entry.
Definition last_entry (rs:list Row.row) := option_map entry (hd_error (rev rs)).
Lemma admitted_rows c bs rs : Row.chunk c <> 0%N -> Row.read_rows c bs = Some rs ->
  Resize.valid (N.to_nat (Row.chunk c)) (N.to_nat (Row.capacity c)) (entries rs).
Proof. revert c rs; induction bs as [|b bs IH]; intros c rs P H; simpl in H.
  - injection H as <-; unfold Resize.valid; simpl; tauto.
  - destruct (Row.decode c b) as [r|] eqn:D; try discriminate.
    destruct (Row.read_rows (Row.advance c r) bs) as [l|] eqn:T; simpl in H; try discriminate.
    injection H as <-. apply Row.decode_exact in D as [_ [_ A]]. unfold Row.admissible in A.
    intros i n [E|In].
    + unfold entry in E; injection E as <- <-. destruct A as [_ [_ [_ [_ [_ [B L]]]]]].
      rewrite L,N2Nat.inj_min,N2Nat.inj_sub,N2Nat.inj_mul. lia.
    + exact (IH (Row.advance c r) l P T _ _ In).
Qed.
Lemma above_previous c bs rs : Row.read_rows c bs = Some rs -> forall p,
 Row.prev c = Some p -> forall r, In r rs -> (p < Row.ordinal r)%N.
Proof. revert c rs; induction bs as [|b bs IH]; intros c rs H; simpl in H.
  - injection H as <-; simpl; tauto.
  - destruct (Row.decode c b) as [a|] eqn:D; try discriminate.
    destruct (Row.read_rows (Row.advance c a) bs) as [l|] eqn:T; simpl in H; try discriminate.
    injection H as <-. intros p P r [<-|In]; apply Row.decode_exact in D as [_ [_ [A _]]]; rewrite P in A; auto.
    specialize (IH _ _ T _ eq_refl _ In); lia.
Qed.
Lemma decoded_highest c bs rs : Row.read_rows c bs = Some rs -> Resize.highest (entries rs) (last_entry rs).
Proof. revert c rs; induction bs as [|b bs IH]; intros c rs H; simpl in H.
  - injection H as <-; reflexivity.
  - destruct (Row.decode c b) as [r|] eqn:D; try discriminate.
    destruct (Row.read_rows (Row.advance c r) bs) as [l|] eqn:T; simpl in H; try discriminate.
    injection H as <-. specialize (IH _ _ T). unfold last_entry in *; simpl rev.
    destruct (rev l) as [|z zs] eqn:E.
    + apply (f_equal (@rev Row.row)) in E; rewrite rev_involutive in E; subst l.
      simpl; split; [auto|]. intros i n [F|F]; [injection F as <- <-; lia|contradiction].
    + cbn [app hd_error option_map] in *. unfold Resize.highest in IH |- *. destruct IH as [InZ Max].
      cbn [entries map]. split; [right; exact InZ|]. intros i n [F|In]; [|exact (Max _ _ In)].
      unfold entry in F; injection F as <- <-.
      assert (In z l) as Z by (apply in_rev; rewrite E; left; reflexivity).
      pose proof (above_previous _ _ _ T _ eq_refl _ Z); unfold entry; simpl; lia.
Qed.
Theorem decoded_resize_refusal c bs rs w : (0 < Row.chunk c)%N -> Row.read_rows c bs = Some rs ->
  let m := entries rs in let h := last_entry rs in
  (Resize.step (N.to_nat (Row.chunk c)) (N.to_nat (Row.capacity c)) w h = Resize.Refuse <->
    Resize.crosses (N.to_nat (Row.chunk c)) w m).
Proof. intros P H; apply Resize.refuse_exactly_protected;
 [apply (admitted_rows c bs rs); [lia|assumption]|exact (decoded_highest _ _ _ H)]. Qed.
