(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
Inductive kind := Accept | Propose | Decline.
Definition classify major minor := if 7 <? major then Propose else if (major =? 7) && (38 <=? minor) then Accept else Decline.
Theorem version_exact major minor : classify major minor=Accept <-> major=7 /\ 38<=minor.
Proof.
 unfold classify. destruct (7 <? major) eqn:H.
 - apply N.ltb_lt in H; split; [discriminate|intros [E _];lia].
 - destruct ((major =? 7) && (38 <=? minor)) eqn:E.
   + apply andb_true_iff in E as [A B]. apply N.eqb_eq in A;apply N.leb_le in B; tauto.
   + split;[discriminate|intros [A B];subst;apply N.leb_le in B;rewrite N.eqb_refl,B in E;discriminate].
Qed.
(* The extended 7.38 wire records used by this profile fit the same reply
   shape. Capability negotiation is confined to accepted versions. A newer major receives a
   version proposal, not the min of two unrelated majors' minor versions. *)
Definition ceiling : N := 41.
Definition reply_minor k offered := match k with Accept=>N.min offered ceiling|_=>ceiling end.
Theorem accepted_bounds major minor : classify major minor=Accept ->
  38<=reply_minor Accept minor /\ reply_minor Accept minor<=minor /\ reply_minor Accept minor<=ceiling.
Proof. rewrite version_exact;unfold reply_minor,ceiling;intros [_ H];lia. Qed.
Theorem compatible_exact minor : minor<=ceiling -> reply_minor Accept minor=minor.
Proof. apply N.min_l. Qed.
Theorem proposal_ceiling minor : reply_minor Propose minor=ceiling. Proof. reflexivity. Qed.
Inductive action := Body | Header | Used | Release.
Definition size k := match k with Accept=>64|Propose=>8|Decline=>0 end.
Definition ops k := (if size k =? 0 then [] else [Body])++[Header;Used;Release].
Definition written k := 16+size k.
Inductive phase := Pending | Ready | Closed.
Definition finish k (ok:action->bool) stop := if forallb ok (ops k) && stop then match k with Accept=>Ready|_=>Pending end else Closed.
Theorem ready_exact k ok stop : finish k ok stop=Ready <-> k=Accept /\ ok Body=true /\ ok Header=true /\ ok Used=true /\ ok Release=true /\ stop=true.
Proof. destruct k, (ok Body) eqn:B,(ok Header) eqn:H,(ok Used) eqn:U,(ok Release) eqn:R,stop;unfold finish;cbn;rewrite ?B,?H,?U,?R;cbn;intuition discriminate. Qed.
Theorem declined_never_opens k ok stop : k<>Accept -> finish k ok stop<>Ready.
Proof. intro H;intro F;apply ready_exact in F;intuition. Qed.
Theorem used_sizes : written Accept=80 /\ written Propose=24 /\ written Decline=16.
Proof. repeat split. Qed.
(* Lower the same predicates and operation lists consumed by the decision and
   publication proofs. Rust `?` aborts before any subsequent operation. *)
Inductive test := NewMajor | Compatible.
Definition pred t major minor := match t with NewMajor=>7 <? major | Compatible=>(major =? 7) && (38 <=? minor) end.
Definition choices := [(NewMajor,Propose);(Compatible,Accept)].
Fixpoint first major minor xs := match xs with []=>Decline|(t,k)::rest=>if pred t major minor then k else first major minor rest end.
Theorem lowering_exact major minor : first major minor choices=classify major minor. Proof. reflexivity. Qed.
Open Scope string_scope.
Definition name k := match k with Accept=>"Kind::Accept"|Propose=>"Kind::Propose"|Decline=>"Kind::Decline" end.
Definition testname t := match t with NewMajor=>"major > 7"|Compatible=>"major == 7 && minor >= 38" end.
Fixpoint emit xs := match xs with []=>"{ "++name Decline++" }"|(t,k)::rest=>"if "++testname t++" { "++name k++" } else "++emit rest end.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Definition token k a := match a with Body=>"out.body(&body[.."++digits (size k)++"])?;"|Header=>"out.header(written, errno)?;"|Used=>"used.element(written)?;"|Release=>"used.release()?;" end.
Definition code k := "{ let written = "++digits (written k)++"; "++String.concat " " (List.map (token k) (ops k))++" Ok("++(match k with Accept=>"true"|_=>"false" end)++") }".
Set Printing Width 1000.
Redirect "init-kind" Eval vm_compute in emit choices.
Redirect "init-accept" Eval vm_compute in code Accept.
Redirect "init-propose" Eval vm_compute in code Propose.
Redirect "init-decline" Eval vm_compute in code Decline.

Definition limit_code := NilZero.string_of_uint (N.to_uint ceiling)++"u32".
Redirect "init-minor" Eval vm_compute in ("match kind { Kind::Accept => minor.min("++limit_code++"), _ => "++limit_code++" }").

(* One optional bit controls a resource limit, not a new operation. Only the
   low flags word is relevant. Proposals and declines never report this pair. *)
Definition page_bit : N := 22.
Definition page_flag := N.shiftl 1 page_bit.
Definition page_reply k offered : N*N := match k with
 | Accept => if N.testbit offered page_bit then (page_flag,1) else (0,0)
 | _ => (0,0) end.
Theorem one_page_exact k f : page_reply k f=(page_flag,1) <-> k=Accept /\ N.testbit f page_bit=true.
Proof. destruct k;unfold page_reply;destruct (N.testbit f page_bit);cbn;intuition congruence. Qed.
Theorem otherwise_clear k f : page_reply k f<>(page_flag,1) -> page_reply k f=(0,0).
Proof. destruct k;unfold page_reply;destruct(N.testbit f page_bit);intuition congruence. Qed.
(* For a direct read whose data occupies one descriptor per page, the header,
   argument, reply header and the entire data buffer fit one four-slot chain.
   This is a descriptor bound, not a liveness theorem for a busy ring. *)
Theorem direct_chain_fits slots k f : 4<=slots -> 3+snd(page_reply k f)<=slots.
Proof. destruct k;unfold page_reply;destruct(N.testbit f page_bit);cbn;lia. Qed.
(* The emitted Rust uses a nonzero mask test rather than testbit. *)
Theorem mask_test_exact f : negb (N.eqb (N.land f page_flag) 0) = N.testbit f page_bit.
Proof.
 assert (H : N.land f page_flag = if N.testbit f page_bit then page_flag else 0).
 { apply N.bits_inj;intro n;rewrite N.land_spec;unfold page_flag;
   rewrite N.shiftl_1_l, N.pow2_bits_eqb. destruct (N.eqb_spec page_bit n) as [<-|D].
   - destruct (N.testbit f page_bit); [rewrite N.pow2_bits_eqb,N.eqb_refl|rewrite N.bits_0];reflexivity.
   - rewrite Bool.andb_false_r. destruct (N.testbit f page_bit);[rewrite N.pow2_bits_eqb;apply eq_sym;apply N.eqb_neq;exact D|apply eq_sym;apply N.bits_0]. }
 rewrite H;destruct (N.testbit f page_bit);reflexivity.
Qed.
Definition set_page_fields := let '(flags,pages) := page_reply Accept page_flag in
 "if offered_flags & "++digits flags++" != 0 { body[12..16].copy_from_slice(&"++digits flags++"u32.to_le_bytes()); body[28..30].copy_from_slice(&"++digits pages++"u16.to_le_bytes()); }".
Redirect "init-pages" Eval vm_compute in set_page_fields.
