(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith PeanoNat List Bool Lia Strings.String Numbers.DecimalString.
Import ListNotations.
(* The common namespace, not SETATTR, defines the stored bytes. *)
From TideGuest Require Export DenseResize.
Local Open Scope N_scope.
Definition masks := [2^3 + 2^6; 2^3 + 2^6 + 2^9].
Definition fields v := existsb (N.eqb v) masks.
Theorem only_size_handle v : fields v=true <-> v=72 \/ v=584.
Proof. unfold fields,masks;cbn;rewrite !orb_true_iff,!N.eqb_eq;intuition discriminate. Qed.
Inductive guard := Owner | Writer | Permission | Fields | Padding | Handle.
Definition rules := [(Owner,13);(Writer,30);(Permission,1);(Fields,95);(Padding,22);(Handle,9)].
Fixpoint refused (test:guard->bool) rs : option N := match rs with []=>None
 | (g,e)::xs=>if test g then refused test xs else Some e end.
Definition test (o w p f z h:bool) g := match g with Owner=>o | Writer=>w | Permission=>p | Fields=>f | Padding=>z | Handle=>h end.
Theorem admitted_exact o w p f z h : refused (test o w p f z h) rules=None <->
 o=true /\ w=true /\ p=true /\ f=true /\ z=true /\ h=true.
Proof. destruct o,w,p,f,z,h;cbn;intuition discriminate. Qed.
Local Open Scope string_scope.
Definition num n := NilZero.string_of_uint (N.to_uint n).
Fixpoint choices (ns:list N) := match ns with []=>"" | [n]=>num n | n::rest=>num n ++ " | " ++ choices rest end.
Definition bad g := match g with Owner=>"request_owner != persona.owner" | Writer=>"!view.is_writable()" | Permission=>"!persona.grant.permits(Grant::RESIZE)"
 | Fields=>"!matches!(valid, " ++ choices masks ++ ")" | Padding=>"!reserved_zero" | Handle=>"!held" end.
Fixpoint render rs := match rs with []=>"{ None }" | (g,e)::xs=>"if " ++ bad g ++ " { Some(" ++ num e ++ ") } else " ++ render xs end.
Set Printing Width 2000.
Redirect "resize-file-gate" Eval vm_compute in render rules.
