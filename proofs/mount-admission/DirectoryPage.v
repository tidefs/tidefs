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

(* The adapter resolves attributes for a captured ordered page before encoding
   any reply bytes. A failed resolution must not become a shorter page or EOF. *)
Section PlusAttributes.
Context {Row Attr Err : Type} (getattr : Row -> Attr + Err).

Fixpoint resolve_plus (rows : list Row) : list (Row * Attr) + Err :=
  match rows with
  | [] => inl []
  | row :: rest =>
      match getattr row with
      | inr err => inr err
      | inl attr =>
          match resolve_plus rest with
          | inl pairs => inl ((row, attr) :: pairs)
          | inr err => inr err
          end
      end
  end.

Theorem plus_success_preserves_every_row rows pairs :
  resolve_plus rows = inl pairs -> map fst pairs = rows.
Proof.
  revert pairs. induction rows as [|row rest IH]; intros pairs H; simpl in H.
  - now inversion H.
  - destruct (getattr row) as [attr|err]; [|discriminate].
    destruct (resolve_plus rest) as [tail|err]; [|discriminate].
    inversion H; subst. simpl. f_equal. now apply IH.
Qed.

Theorem plus_returns_first_error prefix row rest err :
  Forall (fun r => exists attr, getattr r = inl attr) prefix ->
  getattr row = inr err -> resolve_plus (prefix ++ row :: rest) = inr err.
Proof.
  intros Prefix Failed. induction Prefix as [|r rs [attr Read] _ IH].
  - simpl. now rewrite Failed.
  - simpl. now rewrite Read, IH.
Qed.
End PlusAttributes.

(* Linux links only the non-dot positive children in a delivered reply.
   Project that same ordered multiset: distinct names may be hard links to
   the same inode. A full buffer excludes the first non-fitting row. *)
Section PlusReferences.
Context {Row Inode : Type} (cost : Row -> nat) (child : Row -> option Inode).
Definition selected_ref (row : Row) (refs : list Inode) :=
  match child row with Some ino => ino :: refs | None => refs end.
Definition plus_reply_refs delivered rows budget :=
  if delivered : bool then fold_right selected_ref [] (page cost rows budget) else [].

Theorem no_refs_on_refused_plus_reply rows budget :
  plus_reply_refs false rows budget = [].
Proof. reflexivity. Qed.

Theorem plus_refs_follow_emitted_prefix x tail budget :
  plus_reply_refs true (x :: tail) budget =
  if cost x <=? budget then
    selected_ref x (plus_reply_refs true tail (budget - cost x))
  else [].
Proof. unfold plus_reply_refs; simpl. now destruct (cost x <=? budget). Qed.
End PlusReferences.
