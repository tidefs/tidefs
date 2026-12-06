(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle ReceiptTree PlanPath HashLoadTree LeafTree MixRound MixPath MixSite MixValue MixStore FoldValue ParentGuard ParentTree FoldTree.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation act := (LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma)).
Definition root_children {sg} : act (256::sg) 512 := LoweredSyntax.Binop (PrimTyped.Concat 256 256)
 (LoweredSyntax.Var "cv" (MemberHd 256 _)) (LoweredSyntax.Read P0 (Hash FrameHash.LeftTree)).
Definition root_term : term 512 := Term (Push (Push site_scope site_body) xor_halves) root_children.
Lemma first_pair_source : follow (Hash FrameHash.LeftTree) subtree_plan Sample (subtree_path false) None = ([],Some cv_term).
Proof. vm_compute; reflexivity. Qed.
Lemma root_message_source : follow (Hash FrameHash.Message) msg_plan Sample (subtree_path true) None = ([],Some root_term).
Proof. vm_compute; reflexivity. Qed.
Lemma digest_source : follow (Hash FrameHash.CV) cv_plan Sample root_path None = ([],Some cv_term).
Proof. vm_compute; reflexivity. Qed.
Lemma root_binding {sg} (s:state) b (g:prefix sg) (a:act sg 512) :
 value (Hash FrameHash.Message) s b None (Some (Term (Push (Push g a) xor_halves) root_children)) =
 Some (vect_app s.[Hash FrameHash.LeftTree] (fold_cv (obs s a (restore s b g)))).
Proof. reflexivity. Qed.
Local Opaque site_body site_scope outer_scope obs restore mix_round fold_cv.
Lemma root_message_value (s:state) b : value (Hash FrameHash.Message) s b None (Some root_term) =
 Some (vect_app s.[Hash FrameHash.LeftTree] (seventh s.[Hash FrameHash.MixState] s.[Hash FrameHash.Message])).
Proof. refine (eq_trans (root_binding s b site_scope site_body) _). apply (f_equal (fun v => Some (vect_app s.[Hash FrameHash.LeftTree] (fold_cv v)))).
 refine (eq_trans (f_equal (obs s site_body) (bound_message s b)) _). exact (site_value s _ (restore s b outer_scope)). Qed.
