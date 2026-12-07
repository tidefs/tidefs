(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List Arith Lia.
Import ListNotations.

(* One already-open directory, captured in order including dot entries.
   None denotes a wire offset not representable as a nonnegative index. *)
Inductive position := Reject | Scan | End.
Definition classify (c:option comparison) := match c with
| Some Lt=>Scan | Some Eq=>End | _=>Reject end.
Definition locate (off:option nat) n := classify (option_map (fun k=>Nat.compare k n) off).
Theorem eof_exact off n : locate off n = End <-> off = Some n.
Proof.
  destruct off as [k|]; [|simpl; intuition discriminate]. unfold locate; simpl.
  destruct (Nat.compare k n) eqn:C; split; intros H; try discriminate.
  - apply Nat.compare_eq_iff in C; congruence.
  - reflexivity.
  - inversion H; subst. now rewrite Nat.compare_refl in C.
  - inversion H; subst. now rewrite Nat.compare_refl in C.
Qed.
Theorem scan_exact off n : locate off n = Scan <-> exists k, off=Some k /\ k<n.
Proof. destruct off as [k|]; unfold locate; simpl.
  - destruct (Nat.compare k n) eqn:C; simpl; split; try discriminate;
    try (intros [v [E H]]; inversion E; subst; apply Nat.compare_lt_iff in H; congruence).
    intros _. exists k. split; [reflexivity|now apply Nat.compare_lt_iff].
  - split; [discriminate|intros [v [E _]]; discriminate].
Qed.
Inductive stop := BadBuffer | Send.
Definition blocked (emitted:bool) := if emitted then Send else BadBuffer.
Section Rows.
Context {A:Type} (cost:A->nat).
Fixpoint page (rows:list A) budget := match rows with []=>[] | x::xs=>
  if cost x <=? budget then x::page xs (budget-cost x) else [] end.
Lemma page_prefix rows b : page rows b ++ skipn (length (page rows b)) rows=rows.
Proof. revert b. induction rows as [|x xs IH]; intros b; simpl; [reflexivity|].
  destruct (cost x <=? b); simpl; congruence || now rewrite IH. Qed.
Lemma skip_twice (l:list A) a b : skipn b (skipn a l)=skipn (a+b) l.
Proof. revert l. induction a; intros [|h t]; simpl; auto; now rewrite !skipn_nil. Qed.
(* Resume from the last delivered cookie, not from the record that failed to fit. *)
Theorem resume_exact rows k b : let got:=page (skipn k rows) b in
  got ++ skipn (k+length got) rows = skipn k rows.
Proof. simpl. rewrite <- skip_twice. apply page_prefix. Qed.
Theorem first_unfit x xs b : b < cost x -> page (x::xs) b=[] /\ blocked false=BadBuffer.
Proof. intro H. simpl. destruct (Nat.leb_spec (cost x) b); [lia|auto]. Qed.
Theorem first_fits x xs b : cost x <= b -> exists tail,page (x::xs) b=x::tail.
Proof. intro H. simpl. destruct (Nat.leb_spec (cost x) b); [eauto|lia]. Qed.
End Rows.
