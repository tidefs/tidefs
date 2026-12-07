(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify ReadPort WriteProjection SlotIdentity ReceiptTree PlanPath MixSite.
Local Notation act := (LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma)).
Local Notation pl := (@plan unit string reg port (lower_R R) (lower_Sigma Sigma)).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Inductive term (n:nat) : Type := | Term {sig} (g:prefix sig) (x:act sig n) : term n.
Arguments Term {n sig} _ _.
Section Replay.
Variable dst:reg.
Definition assign (r:reg) (v:term (width r)) (old:option (term (width dst))) :=
 match @eq_dec _ reg_equal r dst with left e => Some (eq_rect r (fun i => term (width i)) v dst e) | right _ => old end.
Fixpoint follow {sig} (p:pl sig) : prefix sig -> list bool -> option (term (width dst)) -> list bool * option (term (width dst)) :=
 match p with
 | Keep => fun _ path old => (path,old)
 | Save r x => fun g path old => (path,assign r (Term g x) old)
 | Then a b => fun g path old => let '(tail,v) := follow a g path old in follow b g tail v
 | LetIn x k => fun g => follow k (Push g x)
 | Test _ t e => fun g path old => match path with [] => ([],old) | take::tail =>
   if take then follow t g tail old else follow e g tail old end end.
Context (s:state) (b:bits 1726) (initial:option (bits (width dst))).
Definition value (u:option (term (width dst))) := match u with None => initial | Some (Term g x) => Some (obs s x (restore s b g)) end.
Lemma assigned {sig} g r (x:act sig (width r)) old : value (assign r (Term g x) old) =
 store (D:=reg_equal) dst r (obs s x (restore s b g)) (value old).
Proof. unfold assign,store. destruct (@eq_dec _ reg_equal r dst); [subst|]; reflexivity. Qed.
Lemma follow_sound {sig} (p:pl sig) : forall g path old,
 let '(tail,_,v) := walk (D:=reg_equal) s dst p (restore s b g) path (value old) in
 let '(rest,u) := follow p g path old in tail = rest /\ v = value u.
Proof. induction p; intros g path old; cbn [walk follow]; try (split;reflexivity).
 - split; [reflexivity|symmetry;apply assigned].
 - specialize (IHp1 g path old). destruct (walk (D:=reg_equal) s dst p1 (restore s b g) path (value old)) as [[q1 ok1] v1],(follow p1 g path old) as [q2 v2]. destruct IHp1 as [-> ->].
   specialize (IHp2 g q2 v2). destruct (walk (D:=reg_equal) s dst p2 (restore s b g) q2 (value v2)) as [[q ok] v],(follow p2 g q2 v2); exact IHp2.
 - exact (IHp (Push g a) path old).
 - destruct path as [|take q]; [auto|]. destruct take.
   + specialize (IHp1 g q old). destruct (walk (D:=reg_equal) s dst p1 (restore s b g) q (value old)) as [[r k] v]; exact IHp1.
   + specialize (IHp2 g q old). destruct (walk (D:=reg_equal) s dst p2 (restore s b g) q (value old)) as [[r k] v]; exact IHp2.
Qed.
End Replay.
