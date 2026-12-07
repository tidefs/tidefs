(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool Lia PeanoNat.
Import ListNotations.
Local Open Scope N_scope.
Definition table := list (N*N).
Fixpoint count (xs:table) (id:N) := match xs with []=>0 | (k,n)::t=>if k =? id then n else count t id end.
Fixpoint discard (xs:table) (id:N) := match xs with []=>[] | (k,n)::t=>if k =? id then discard t id else (k,n)::discard t id end.
Definition put (xs:table) id n := if n =? 0 then discard xs id else (id,n)::discard xs id.
Lemma count_discard xs id : count (discard xs id) id = 0.
Proof. induction xs as [|[k n] t IH];cbn;auto;destruct (k =? id) eqn:E;cbn;auto;rewrite E;auto. Qed.
Lemma count_put xs id n : count (put xs id n) id=n.
Proof. unfold put;destruct (n =? 0) eqn:E;[apply N.eqb_eq in E;subst;apply count_discard|];cbn;rewrite N.eqb_refl;auto. Qed.
Lemma count_discard_other xs id k : id<>k -> count (discard xs id) k=count xs k.
Proof. intro H;induction xs as [|[x n] t IH];cbn;auto;destruct (x =? id) eqn:E;cbn.
 - apply N.eqb_eq in E;subst;rewrite (proj2 (N.eqb_neq _ _) H);auto.
 - rewrite IH;auto. Qed.
Lemma count_put_other xs id n k : id<>k -> count (put xs id n) k=count xs k.
Proof. intro H;unfold put;destruct (n =? 0);cbn;[|rewrite (proj2 (N.eqb_neq _ _) H)];apply count_discard_other;auto. Qed.
Inductive op := Grant | Forget (n:N).
Definition max_count:N := 18446744073709551615.
Definition next limit slots old id cmd : option N := if id =? 0 then None else
 match cmd with Grant=>if (old <? max_count) && ((0 <? old) || (slots <? limit)) then Some (old+1) else None
 | Forget n=>if (0 <? n) && (n <=? old) then Some (old-n) else None end.
Inductive session := Live (rows:table) | Closed.
Definition step limit s id cmd := match s with Closed=>(s,false) | Live xs=>match next limit (N.of_nat(length xs)) (count xs id) id cmd with None=>(s,false) | Some n=>(Live (put xs id n),true) end end.
Definition reset (_:session) := Closed.
Theorem refused_is_atomic limit s id cmd : snd(step limit s id cmd)=false -> fst(step limit s id cmd)=s.
Proof. destruct s;cbn;auto;destruct(next _ _ _ _ _);cbn;congruence. Qed.
Theorem exact_debit limit xs id n ys : step limit (Live xs) id (Forget n)=(Live ys,true) -> 0<n /\ n<=count xs id /\ count ys id+n=count xs id.
Proof. unfold step,next;destruct (id =? 0);[discriminate|];destruct ((0 <? n) && (n <=? count xs id)) eqn:E;[|discriminate];intro H;inversion H;subst;apply andb_true_iff in E as [A B];apply N.ltb_lt in A;apply N.leb_le in B;rewrite count_put;lia. Qed.
Theorem exact_grant limit xs id ys : step limit (Live xs) id Grant=(Live ys,true) -> count ys id=count xs id+1 /\ count ys id<=max_count.
Proof. unfold step,next;destruct(id =? 0);[discriminate|];destruct ((_ <? _) && _) eqn:E;[|discriminate];intro H;inversion H;subst;apply andb_true_iff in E as [A _];apply N.ltb_lt in A;rewrite count_put;lia. Qed.
Theorem other_node_unchanged limit xs id cmd ys k : id<>k -> step limit (Live xs) id cmd=(Live ys,true) -> count ys k=count xs k.
Proof. intros H;unfold step;destruct(next _ _ _ _ _);[|discriminate];intro E;inversion E;subst;apply count_put_other;auto. Qed.
Definition world := nat->session.
Definition update (w:world) who (s:session) : world := fun x=>if Nat.eq_dec who x then s else w x.
Theorem other_attachment_unchanged (w:world) a b s : a<>b -> update w a s b=w b.
Proof. unfold update;destruct(Nat.eq_dec a b);congruence. Qed.
Theorem reset_is_terminal old limit id cmd : step limit (reset old) id cmd=(Closed,false).
Proof. reflexivity. Qed.

Lemma discard_no_growth xs id : (length (discard xs id) <= length xs)%nat.
Proof. induction xs as [|[k n] t IH]; cbn; [lia|]. destruct (k =? id); cbn; lia. Qed.
Lemma discard_releases_slot xs id : 0 < count xs id -> (length (discard xs id) < length xs)%nat.
Proof.
 induction xs as [|[k n] t IH]; cbn; [lia|]. destruct (k =? id); cbn.
 - pose proof (discard_no_growth t id); lia.
 - intro H; specialize (IH H); lia.
Qed.
Theorem full_debit_releases_slot limit xs id ys :
 step limit (Live xs) id (Forget (count xs id)) = (Live ys,true) ->
 (length ys < length xs)%nat.
Proof.
 unfold step,next; destruct (id =? 0); [discriminate|].
 rewrite N.leb_refl,andb_true_r; destruct (0 <? count xs id) eqn:E; [|discriminate].
 intro H; inversion H; subst. unfold put; rewrite N.sub_diag; cbn.
 apply discard_releases_slot; now apply N.ltb_lt.
Qed.
Theorem preserves_slot_budget limit xs id cmd ys :
 N.of_nat (length xs) <= limit -> step limit (Live xs) id cmd = (Live ys,true) ->
 N.of_nat (length ys) <= limit.
Proof.
 intros H; unfold step,next; destruct (id =? 0); [discriminate|].
 pose proof (discard_no_growth xs id) as D. destruct cmd.
 - destruct ((_ <? _) && _) eqn:E; [|discriminate]. intro Hs; inversion Hs; subst.
   apply andb_true_iff in E as [_ E]; apply orb_true_iff in E.
   unfold put; destruct (_ =? 0); cbn [length]; try lia.
   destruct E as [P|P]; apply N.ltb_lt in P; [apply discard_releases_slot in P|]; lia.
 - destruct ((0 <? n) && (n <=? count xs id)) eqn:E; [|discriminate].
   intro Hs; inversion Hs; subst. apply andb_true_iff in E as [P Q].
   apply N.ltb_lt in P; apply N.leb_le in Q.
   assert (0 < count xs id) as C by lia; apply discard_releases_slot in C.
   unfold put; destruct (_ =? 0); cbn [length]; lia.
Qed.

(* One inode's entire count may be returned before the same inode is looked up
   again. No debit is possible in the gap. A previously full but bounded
   ledger has room for a fresh grant rather than resurrecting the old count. *)
Theorem regrant_after_full_debit limit xs id ys :
  id <> 0 -> N.of_nat (length xs) <= limit ->
  step limit (Live xs) id (Forget (count xs id)) = (Live ys,true) ->
  step limit (Live ys) id (Forget 1) = (Live ys,false) /\
  exists zs, step limit (Live ys) id Grant = (Live zs,true) /\ count zs id = 1.
Proof.
  intros I B F. pose proof (exact_debit _ _ _ _ _ F) as [_ [_ D]].
  pose proof (full_debit_releases_slot _ _ _ _ F) as S.
  assert (Z:count ys id=0) by lia.
  assert (R:(N.of_nat (length ys) <? limit)=true) by (apply N.ltb_lt;lia).
  unfold step,next; rewrite (proj2 (N.eqb_neq _ _) I), Z, R.
  split; [reflexivity|]. exists (put ys id 1); split; [reflexivity|apply count_put].
Qed.
