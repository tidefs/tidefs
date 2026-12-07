(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* Use OCaml's lexer to distinguish code and literals from comments.
   Extraction wraps the type signatures in documentation comments too. *)
let chunks filename =
  let source = In_channel.with_open_bin filename In_channel.input_all in
  let lexbuf = Lexing.from_string source in
  Location.init lexbuf filename;
  Lexer.init ();
  let space = function ' ' | '\t' | '\r' | '\n' | '\012' -> true | _ -> false in
  let rec leading i stop =
    if i < stop && space source.[i] then leading (i + 1) stop else i
  in
  let rec take start acc =
    let token = Lexer.token_with_comments lexbuf in
    let stop = Lexing.lexeme_end lexbuf in
    let first = leading start stop in
    let acc =
      if first = stop then acc
      else
        let text = String.sub source first (stop - first) in
        let text = match token with
          | (Parser.COMMENT _ | Parser.DOCSTRING _) when String.starts_with ~prefix:"(*" text ->
              String.map (fun c -> if space c then ' ' else c) text
              |> String.split_on_char ' ' |> List.filter ((<>) "") |> String.concat " "
          | _ -> text
        in
        text :: acc
    in
    match token with Parser.EOF -> List.rev acc | _ -> take stop acc
  in
  take 0 []

let () =
  if Array.length Sys.argv <> 3 then begin
    prerr_endline "usage: compare-extraction CHECKED.ml GENERATED.ml";
    exit 2
  end;
  let old_path = Sys.argv.(1) and new_path = Sys.argv.(2) in
  try
    if chunks old_path <> chunks new_path then begin
      Printf.eprintf "OCaml extraction changed: %s vs %s\n" old_path new_path;
      exit 1
    end
  with error ->
    Location.report_exception Format.err_formatter error;
    exit 2
