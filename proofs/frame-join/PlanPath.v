(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import LoweredSemantics.
Require Import ReadPort WriteProjection.
(* Check a proposed path through a register-write projection. Evaluate every
   guard it depends on, but do not unfold untaken compression/parent trees. *)
Section Path.
Context {pos var reg port:Type} {D:EqDec reg} {W:reg -> nat} {S:port -> CExternalSignature}.
Context {E:Env reg} (s:E.(env_t) (fun r => bits (W r))) (dst:reg).
Local Notation pl := (@plan pos var reg port W S).
Local Notation value := (option (bits (W dst))).
Fixpoint walk {sig} (p:pl sig) : lcontext sig -> list bool -> value -> list bool * bool * value :=
 match p with
 | Keep => fun _ path old => (path,true,old)
 | Save r x => fun g path old => (path,true,store (D:=D) dst r (obs s x g) old)
 | Then x y => fun g path old => let '(tail,a,v) := walk x g path old in
   let '(rest,b,w) := walk y g tail v in (rest,a && b,w)
 | LetIn x y => fun g => walk y (CtxCons _ (obs s x g) g)
 | Test x t e => fun g path old => match path with [] => ([],false,old) | take::tail =>
   let '(rest,ok,v) := if take then walk t g tail old else walk e g tail old in
   (rest,Bool.eqb (Bits.single (obs s x g)) take && ok,v) end end.
Lemma walk_sound {sig} (p:pl sig) : forall g path old rest v, walk p g path old = (rest,true,v) ->
 eval_plan (D:=D) s dst p g old = v.
Proof. induction p; intros g path old rest v Run; cbn [walk] in Run; cbn [eval_plan]; try congruence.
 - destruct (walk p1 g path old) as [[q a] first] eqn:A, (walk p2 g q first) as [[r b] last] eqn:B.
   injection Run as <- OK <-. apply Bool.andb_true_iff in OK as [-> ->]. rewrite (IHp1 _ _ _ _ _ A). exact (IHp2 _ _ _ _ _ B).
 - eapply IHp; exact Run.
 - destruct path as [|take q]; [discriminate|]. destruct take.
   + destruct (walk p1 g q old) as [[r b] x] eqn:T. injection Run as <- OK <-. apply Bool.andb_true_iff in OK as [C ->].
     destruct (Bits.single (obs s a g)); [exact (IHp1 _ _ _ _ _ T)|discriminate].
   + destruct (walk p2 g q old) as [[r b] x] eqn:T. injection Run as <- OK <-. apply Bool.andb_true_iff in OK as [C ->].
     destruct (Bits.single (obs s a g)); [discriminate|exact (IHp2 _ _ _ _ _ T)].
Qed.
End Path.
