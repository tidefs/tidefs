(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.Compare_dec Arith.PeanoNat Lia.
Import ListNotations.
(* OPENDIR has already captured verified names. Cookies count rows from the
   beginning of that stream, including dot and dotdot, not live names. *)
Definition suffix_with {A B I} (number:A->B) (skip:I->B->B) xs k := skip k (number xs).
Section Stream.
Context {A:Type}.
Fixpoint number i (xs:list A) := match xs with []=>[] | x::tl=>(S i,x)::number (S i) tl end.
Definition remaining xs k := suffix_with (number 0) (@skipn _) xs k.
Lemma count i xs : length (number i xs)=length xs.
Proof. revert i;induction xs;simpl;auto. Qed.
Lemma skip_number k i xs : skipn k (number i xs)=number (i+k) (skipn k xs).
Proof. revert i xs;induction k;intros i [|x tl];cbn;rewrite ?Nat.add_0_r;auto. rewrite IHk;f_equal;lia. Qed.
Theorem next_row xs k x tl : skipn k xs=x::tl -> remaining xs k=(S k,x)::number (S k) tl.
Proof. unfold remaining,suffix_with;rewrite skip_number;intros ->;reflexivity. Qed.
Lemma skip_twice {B} a b (xs:list B) : skipn a (skipn b xs)=skipn (b+a) xs.
Proof. revert xs;induction b;intros [|x tl];cbn;auto;now destruct a. Qed.
(* The reply buffer accepts a prefix; the first row that did not fit is not
   consumed. The caller resumes at the cookie of the last accepted row. *)
Theorem resume xs k fit : let rows:=remaining xs k in firstn fit rows ++ remaining xs (k+length(firstn fit rows))=rows.
Proof. cbn zeta;unfold remaining,suffix_with;rewrite <-skip_twice,length_firstn. set (ys:=skipn k (number 0 xs)). destruct (le_dec fit (length ys)).
 - rewrite Nat.min_l by lia;apply firstn_skipn.
 - rewrite Nat.min_r by lia;rewrite skipn_all,app_nil_r;apply firstn_all2;lia. Qed.
Theorem past_end xs k : length xs<=k -> remaining xs k=[].
Proof. unfold remaining,suffix_with;intro H;apply skipn_all2;now rewrite count. Qed.
Theorem word_clip xs k bound : length xs<=bound -> remaining xs (Nat.min k bound)=remaining xs k.
Proof. intros H;destruct (le_dec k bound);[now rewrite Nat.min_l by lia|rewrite Nat.min_r by lia;rewrite !past_end by lia;auto]. Qed.
End Stream.

Lemma cookie_bounds {A} i (xs:list A) c v : In (c,v) (number i xs) -> i<c<=i+length xs.
Proof. revert i;induction xs as [|x tl IH];cbn;[tauto|]. intros i [E|InTl];[inversion E;lia|specialize (IH _ InTl);lia]. Qed.
