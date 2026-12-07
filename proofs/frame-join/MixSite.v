(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify ReadPort WriteProjection SlotIdentity LeafTree.
Local Notation act := (LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma)).
Local Notation pl := (@plan unit string reg port (lower_R R) (lower_Sigma Sigma)).
(* Retain the lexical environment as syntax. Expanding the concrete 512-bit
   result into every occurrence of its bound variable loses the sharing in
   the lowered verifier. The write proof checks the selected site itself. *)
Inductive prefix : lsig -> Type :=
| Sample : prefix [1726]
| Push {sig n} (g:prefix sig) (x:act sig n) : prefix (n::sig).
Inductive binding : Type := | Bound {sig n} (g:prefix sig) (a:act sig n) : binding.
Fixpoint wide {sig} (p:pl sig) : prefix sig -> list binding := match p with
 | @LetIn _ _ _ _ _ _ _ n a k => fun g => let rest := wide k (Push g a) in if Nat.eqb n 512 then Bound g a :: rest else rest
 | Then a b | Test _ a b => fun g => wide a g ++ wide b g | _ => fun _ => [] end.
Definition site := Eval vm_compute in (List.nth 1 (wide mix_plan Sample) (Bound Sample (LoweredSyntax.Const Ob))).
Definition site_sig := match site with @Bound sig _ _ _ => sig end.
Definition site_width := match site with @Bound _ n _ _ => n end.
Definition scope_of (b:binding) : prefix (match b with @Bound sig _ _ _ => sig end) := match b with Bound g _ => g end.
Definition arg_of (b:binding) : act (match b with @Bound sig _ _ _ => sig end) (match b with @Bound _ n _ _ => n end) := match b with Bound _ a => a end.
Definition site_scope := Eval vm_compute in (scope_of site).
Definition site_body := Eval vm_compute in (arg_of site).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Fixpoint restore (s:state) b {sig} (g:prefix sig) : lcontext sig := match g with
 | Sample => sample_ctx b | Push t x => let ctx := restore s b t in CtxCons _ (obs s x ctx) ctx end.
