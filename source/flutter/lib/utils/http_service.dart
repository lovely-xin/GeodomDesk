import 'dart:convert';
import 'package:flutter/foundation.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:http/http.dart' as http;
import '../models/platform_model.dart';
import 'package:flutter_hbb/common.dart';
export 'package:http/http.dart' show Response;

enum HttpMethod { get, post, put, delete }

class HttpService {
  HttpService({bool reuseConnection = false})
      : _reuseConnection = reuseConnection;

  final bool _reuseConnection;
  http.Client? _client;

  void close() {
    _client?.close();
    _client = null;
  }

  Future<http.Response> sendRequest(
    Uri url,
    HttpMethod method, {
    Map<String, String>? headers,
    dynamic body,
  }) async {
    headers ??= {'Content-Type': 'application/json'};

    // Use Rust HTTP implementation for non-web platforms for consistency.
    var useFlutterHttp = (isWeb || kIsWeb);
    if (!useFlutterHttp) {
      final enableFlutterHttpOnRust =
          mainGetLocalBoolOptionSync(kOptionEnableFlutterHttpOnRust);
      // Use flutter http if:
      // Not `enableFlutterHttpOnRust` and no proxy is set
      useFlutterHttp =
          !(enableFlutterHttpOnRust || await bind.mainGetProxyStatus());
    }

    // An old account's late success or 401 must not update the new account.
    final authorization = headers['Authorization'];
    void checkAccount() {
      if (authorization != null &&
          authorization.startsWith('Bearer ') &&
          authorization != getHttpHeaders()['Authorization']) {
        throw http.ClientException('Account changed');
      }
    }

    checkAccount();
    final http.Response response;
    if (useFlutterHttp) {
      response = await _pollFlutterHttp(url, method, headers: headers, body: body);
    } else {
      final json = await bind
          .mainHttpRequest(
              url: url.toString(),
              method: method.name,
              body: body,
              header: jsonEncode(headers))
          .single
          .timeout(const Duration(seconds: 60));
      if (json.isEmpty) throw http.ClientException('The HTTP request failed');
      response = _parseHttpResponse(json);
    }
    checkAccount();
    return response;
  }

  // Native HTTP already bounds each attempt, including TCP fallback. Allow
  // it to finish before the outer bridge deadline. Dart has only one attempt.
  static const _requestTimeout = Duration(seconds: 30);

  Future<http.Response> _pollFlutterHttp(
    Uri url,
    HttpMethod method, {
    Map<String, String>? headers,
    dynamic body,
  }) async {
    final client =
        _reuseConnection ? (_client ??= http.Client()) : http.Client();
    try {
      var response = http.Response('', 400);

      switch (method) {
        case HttpMethod.get:
          response =
              await client.get(url, headers: headers).timeout(_requestTimeout);
          break;
        case HttpMethod.post:
          response = await client
              .post(url, headers: headers, body: body)
              .timeout(_requestTimeout);
          break;
        case HttpMethod.put:
          response = await client
              .put(url, headers: headers, body: body)
              .timeout(_requestTimeout);
          break;
        case HttpMethod.delete:
          response = await client
              .delete(url, headers: headers, body: body)
              .timeout(_requestTimeout);
          break;
        default:
          throw Exception('Unsupported HTTP method');
      }

      return response;
    } catch (_) {
      if (_reuseConnection) close();
      rethrow;
    } finally {
      if (!_reuseConnection) client.close();
    }
  }

  http.Response _parseHttpResponse(String responseJson) {
    try {
      var parsedJson = jsonDecode(responseJson);
      String body = parsedJson['body'];
      Map<String, String> headers = {};
      for (var key in parsedJson['headers'].keys) {
        headers[key] = parsedJson['headers'][key];
      }
      int statusCode = parsedJson['status_code'];
      // Rust supplied text. Do not encode Chinese names as Latin-1 when
      // an older server omits the charset from Content-Type.
      return http.Response.bytes(utf8.encode(body), statusCode, headers: headers);
    } catch (_) {
      throw const FormatException('Failed to parse the API response');
    }
  }
}

Future<http.Response> get(Uri url, {Map<String, String>? headers}) async {
  return await HttpService().sendRequest(url, HttpMethod.get, headers: headers);
}

Future<http.Response> post(Uri url,
    {Map<String, String>? headers, Object? body, Encoding? encoding}) async {
  return await HttpService()
      .sendRequest(url, HttpMethod.post, body: body, headers: headers);
}

Future<http.Response> put(Uri url,
    {Map<String, String>? headers, Object? body, Encoding? encoding}) async {
  return await HttpService()
      .sendRequest(url, HttpMethod.put, body: body, headers: headers);
}

Future<http.Response> delete(Uri url,
    {Map<String, String>? headers, Object? body, Encoding? encoding}) async {
  return await HttpService()
      .sendRequest(url, HttpMethod.delete, body: body, headers: headers);
}
