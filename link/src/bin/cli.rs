use std::{
    io::{self, Write},
    process::ExitCode,
};

fn main() -> ExitCode {
    let parsed: Result<Vec<_>, _> = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string())
        .collect();
    let (reply,code)=match parsed {
        Ok(args)=>match geodomlink::cli(args) {
            Ok(reply)=>(reply,ExitCode::SUCCESS),
            Err(e)=>(geodomlink::error(e).to_string(),ExitCode::FAILURE)
        },
        Err(_)=>(serde_json::json!({"ok":false,"code":"invalid_arguments","error":"参数需要有效的 Unicode 文本","next":"check_arguments"}).to_string(),ExitCode::FAILURE),
    };
    // A caller may abandon the response after starting an operation. Do not
    // panic on a closed pipe or resubmit a command with an unknown outcome.
    if writeln!(io::stdout().lock(), "{reply}").is_err() {
        return ExitCode::FAILURE;
    }
    code
}
